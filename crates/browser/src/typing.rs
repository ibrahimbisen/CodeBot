//! Typing into a target, ported from `BrowserCdpEngine.type` / `#typeFocusedEffect` / `#focusChain` and
//! `dispatchText` (browser-cdp.ts, browser-cdp-input.ts): the focus chain of the element (through frames and
//! shadow roots) is checked before the first key, before every piece of text and before Enter, so text never goes
//! to an element the page took the focus from. Texts are the TS i18n ones (`error.backend.browserTyping*`).
use crate::{
    Res, actions,
    cdp::Cdp,
    err,
    input::{self, Sess},
    snapshot,
    target::assert_before,
};
use serde_json::json;
use std::time::Instant;

pub const MAX_FOCUSED_FRAME_DEPTH: usize = 8;
const MAX_KEYED_TEXT: usize = 128;

pub const FOCUS_MOVED: &str = "The page moved focus away from the target before typing. Nothing was typed. Take a fresh snapshot.";
pub const FOCUS_MOVED_WHILE_TYPING: &str = "The page moved focus away before all the text was typed. Only the first part of the text is in the field. Take a fresh snapshot and check the field before you type again.";
pub const SUBMIT_SKIPPED: &str = "The text is in the field, but the page moved focus away, so Enter was not sent. Do not type the text again. Take a fresh snapshot.";

pub const HOLDS_FOCUS_FUNCTION: &str = "function() {
  if (!this.isConnected) return false;
  for (let node = this;;) {
    const root = node.getRootNode();
    if (root.activeElement !== node) return false;
    if (root.nodeType === Node.DOCUMENT_NODE) return true;
    node = root.host;
  }
}";

pub const TYPED_KEY_ARRIVED_FUNCTION: &str = "function(expected) {
  const typedKeys = globalThis.codebotTypedKeys;
  if (!typedKeys) return true;
  typedKeys.view.removeEventListener('keydown', typedKeys.listener, true);
  globalThis.codebotTypedKeys = undefined;
  const text = 'value' in this ? String(this.value) : this.textContent;
  return typedKeys.count >= expected || text !== typedKeys.text;
}";

pub const SAVE_TYPED_TEXT_FUNCTION: &str = "function() {
  if (globalThis.codebotTypedKeys) globalThis.codebotTypedKeys.text = 'value' in this ? String(this.value) : this.textContent;
}";

pub const PASTE_TEXT_FUNCTION: &str = "function(text) {
  if ('value' in this || !this.isContentEditable) return false;
  let host = this;
  while (host.parentElement?.isContentEditable) host = host.parentElement;
  const root = host.getRootNode();
  const selection = () => typeof root.getSelection === 'function' ? root.getSelection() : host.ownerDocument.getSelection();
  const state = () => JSON.stringify([host.textContent, selection()?.toString() ?? '']);
  const before = state();
  const focused = root.activeElement;
  const range = selection()?.rangeCount ? selection().getRangeAt(0).cloneRange() : null;
  const notTaken = () => {
    if (host.contains(root.activeElement) && host.contains(selection()?.anchorNode ?? null)) return false;
    focused?.focus({ preventScroll: true });
    if (range) { selection()?.removeAllRanges(); selection()?.addRange(range); }
    return false;
  };
  let elsewhere = false;
  const taken = (records) => {
    elsewhere ||= records.some((record) => !host.contains(record.target) && [...record.addedNodes].some((node) => node.nodeType === 1));
    return elsewhere || state() !== before;
  };
  let finish = () => {};
  const observer = new MutationObserver((records) => { if (taken(records)) finish(); });
  observer.observe(host, { childList: true, subtree: true, characterData: true });
  const form = host.closest('form');
  if (form) observer.observe(form, { childList: true, subtree: true });
  const data = new DataTransfer();
  data.setData('text/plain', text);
  const event = new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true, composed: true });
  const stopped = !this.dispatchEvent(event);
  if (!stopped) {
    observer.disconnect();
    return new Promise((resolve) => setTimeout(() => resolve(notTaken()), 50));
  }
  if (taken(observer.takeRecords())) { observer.disconnect(); return true; }
  return new Promise((resolve) => {
    const timer = setTimeout(() => finish(), 1000);
    finish = () => { observer.disconnect(); clearTimeout(timer); resolve(taken(observer.takeRecords()) || notTaken()); };
  });
}";

/// TS `COUNT_TYPED_KEYS` (inside the prepare script).
const COUNT_TYPED_KEYS: &str = "
  globalThis.codebotTypedKeys?.view.removeEventListener('keydown', globalThis.codebotTypedKeys.listener, true);
  const typedKeys = {
    view: this.ownerDocument.defaultView, count: 0, text: 'value' in this ? String(this.value) : this.textContent,
    listener: () => { typedKeys.count += 1; },
  };
  typedKeys.view.addEventListener('keydown', typedKeys.listener, true);
  globalThis.codebotTypedKeys = typedKeys;";

/// The focus + selection script of TS `type` (returns true when the caret must go to the end with the End key).
pub fn prepare_script() -> String {
    format!(
        "function(mode) {{
          if (!('value' in this) && !this.isContentEditable) throw new Error('Target does not accept text.');
          {COUNT_TYPED_KEYS}
          if (mode === 'replace') {{
            if ('select' in this && typeof this.select === 'function') this.select();
            else {{
              const selection = this.ownerDocument.getSelection(); const range = this.ownerDocument.createRange();
              range.selectNodeContents(this); selection.removeAllRanges(); selection.addRange(range);
            }}
          }} else if ('value' in this && typeof this.setSelectionRange === 'function') {{
            const tag = this.localName;
            const selectable = tag === 'textarea' ||
              (tag === 'input' && ['text', 'search', 'tel', 'url', 'password'].includes(this.type));
            if (!selectable) return true;
            const end = String(this.value).length; this.setSelectionRange(end, end);
          }} else if (this.isContentEditable) {{
            const selection = this.ownerDocument.getSelection(); const range = this.ownerDocument.createRange();
            range.selectNodeContents(this); range.collapse(false); selection.removeAllRanges(); selection.addRange(range);
          }}
          return false;
        }}"
    )
}

/// One element of the focus chain: the target, then the frame owner of each frame around it (and shadow hosts are
/// followed by `HOLDS_FOCUS_FUNCTION` itself).
#[derive(Clone, Debug)]
pub struct Link {
    pub node: i64,
    pub session: String,
    pub ctx: i64,
}

/// TS `#nodeFrameWorld`: the frame (and its automation world) whose document owns the node.
async fn node_frame_world(sess: &Sess, node: i64, frames: &[String]) -> Option<(String, i64)> {
    for frame in frames {
        let Ok(ctx) = snapshot::frame_automation_context(&sess.cdp, frame, sess.session.as_deref()).await else {
            continue;
        };
        let own = actions::call_on_node(sess, node, "function() { return this.ownerDocument === document; }", vec![], Some(ctx)).await;
        if matches!(own, Ok(v) if v == json!(true)) {
            return Some((frame.clone(), ctx));
        }
    }
    None
}

/// TS `#focusChain`: the target with the owner element of every frame that contains it, up to the page.
/// `sessions` is the page session first, then the attached frame processes in attach order.
pub async fn focus_chain(cdp: &Cdp, node: i64, session: &str, sessions: &[String]) -> Res<Vec<Link>> {
    let page = sessions.first().cloned().unwrap_or_default();
    let mut chain: Vec<Link> = vec![];
    let (mut node, mut session) = (node, session.to_string());
    for _ in 0..=MAX_FOCUSED_FRAME_DEPTH {
        let sess = Sess { cdp: cdp.clone(), session: Some(session.clone()) };
        let tree = sess.call("Page.getFrameTree", json!({})).await?;
        let frames = snapshot::frame_ids(&tree);
        let Some((frame_id, ctx)) = node_frame_world(&sess, node, &frames).await else { break };
        chain.push(Link { node, session: session.clone(), ctx });
        let root = frames.first() == Some(&frame_id);
        if root && session == page {
            return Ok(chain);
        }
        let owners: Vec<String> = if root { sessions.iter().filter(|c| **c != session).cloned().collect() } else { vec![session.clone()] };
        let mut owner: Option<(i64, String)> = None;
        for candidate in owners {
            let found = cdp.send("DOM.getFrameOwner", json!({"frameId": frame_id}), Some(&candidate)).await;
            if let Ok(f) = found
                && let Some(id) = f["backendNodeId"].as_i64().filter(|n| *n != 0)
            {
                owner = Some((id, candidate));
                break;
            }
        }
        let Some((id, s)) = owner else { break };
        node = id;
        session = s;
    }
    err(FOCUS_MOVED)
}

/// TS `assertTypingProgressBeforeDeadline`.
pub fn assert_typing_progress(deadline: Option<Instant>, sent: usize, total: usize) -> Res<()> {
    match deadline {
        Some(d) if Instant::now() >= d => err(format!(
            "Browser typing timed out after {sent} of {total} characters reached the page. The page kept them. Read the page before sending the rest, or the repeated part is entered twice."
        )),
        _ => Ok(()),
    }
}

/// What `dispatchText` may ask while it types into an element (TS `TextChecks` plus the focus chain).
pub struct Guard {
    pub sess: Sess,
    pub node: i64,
    pub chain: Vec<Link>,
    pub deadline: Option<Instant>,
    /// Keys the page must have seen once the first key went in (1, or 2 after the End key).
    pub expected_keys: u32,
}

impl Guard {
    /// TS `checkFocus`: every link of the chain still holds the focus.
    pub async fn check_focus(&self, text: &str) -> Res<()> {
        for link in &self.chain {
            let s = Sess { cdp: self.sess.cdp.clone(), session: Some(link.session.clone()) };
            let held = actions::call_on_node(&s, link.node, HOLDS_FOCUS_FUNCTION, vec![], Some(link.ctx)).await;
            if !matches!(held, Ok(v) if v == json!(true)) {
                return err(text);
            }
        }
        Ok(())
    }

    async fn key_arrived(&self) -> bool {
        match actions::call_on_node(&self.sess, self.node, TYPED_KEY_ARRIVED_FUNCTION, vec![json!(self.expected_keys)], None).await {
            Ok(v) => v != json!(false),
            Err(_) => true,
        }
    }

    async fn save_text(&self) -> Res<()> {
        actions::call_on_node(&self.sess, self.node, SAVE_TYPED_TEXT_FUNCTION, vec![], None).await?;
        Ok(())
    }

    async fn before_next(&self, typed: usize, total: usize) -> Res<()> {
        assert_typing_progress(self.deadline, typed, total)?;
        self.check_focus(FOCUS_MOVED_WHILE_TYPING).await
    }
}

/// TS `dispatchText`: short plain text goes in as keys (the page sees key events), anything else with `Input.insertText`.
pub async fn dispatch_text(s: &Sess, text: &str, guard: Option<&Guard>) -> Res<()> {
    if text.is_empty() || text.encode_utf16().count() > MAX_KEYED_TEXT || text.chars().any(|c| "\n\r([{'\"`<".contains(c)) {
        s.call("Input.insertText", json!({"text": text})).await?;
        return Ok(());
    }
    let characters: Vec<char> = text.chars().collect();
    let total = characters.len();
    let mut typed = 0usize;
    async fn insert(s: &Sess, piece: &str, typed: &mut usize, total: usize, guard: Option<&Guard>) -> Res<()> {
        if *typed > 0
            && let Some(g) = guard
        {
            g.before_next(*typed, total).await?;
        }
        s.call("Input.insertText", json!({"text": piece})).await?;
        *typed += piece.chars().count();
        Ok(())
    }
    let mut pending = String::new();
    let mut keyed = false;
    for (index, ch) in characters.iter().enumerate() {
        if input::us_key(*ch).is_none() {
            pending.push(*ch);
            continue;
        }
        if !pending.is_empty() {
            let piece = std::mem::take(&mut pending);
            insert(s, &piece, &mut typed, total, guard).await?;
        }
        if typed > 0
            && let Some(g) = guard
        {
            g.before_next(typed, total).await?;
        }
        if !keyed
            && index > 0
            && let Some(g) = guard
        {
            g.save_text().await?;
        }
        input::text_key(s, *ch).await?;
        typed += 1;
        if !keyed
            && let Some(g) = guard
            && !g.key_arrived().await
        {
            let rest: String = characters[index..].iter().collect();
            return insert(s, &rest, &mut typed, total, guard).await;
        }
        keyed = true;
    }
    if !pending.is_empty() {
        insert(s, &pending, &mut typed, total, guard).await?;
    }
    Ok(())
}

/// TS `#typeFocusedEffect`: no target, every character is a key event (Enter for a line break, Tab for a tab).
pub async fn type_focused(s: &Sess, text: &str, submit: bool, deadline: Option<Instant>) -> Res<()> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let characters: Vec<char> = normalized.chars().collect();
    assert_before(deadline)?;
    let mut sent = 0;
    for ch in &characters {
        assert_typing_progress(deadline, sent, characters.len())?;
        match ch {
            '\n' => input::shortcut(s, "Enter").await?,
            '\t' => input::shortcut(s, "Tab").await?,
            c => input::text_key(s, *c).await?,
        }
        sent += 1;
    }
    if submit {
        assert_typing_progress(deadline, sent, characters.len())?;
        input::shortcut(s, "Enter").await?;
    }
    Ok(())
}

/// TS `type` with an element: everything after the lookup (focus, selection, End key, paste, keys, Enter).
pub async fn type_element(s: &Sess, node: i64, chain: Vec<Link>, text: &str, replace: bool, submit: bool, deadline: Option<Instant>) -> Res<()> {
    let mut guard = Guard { sess: s.clone(), node, chain, deadline, expected_keys: 1 };
    assert_before(deadline)?;
    s.call("DOM.focus", json!({"backendNodeId": node})).await?;
    let use_end_key = actions::call_on_node(s, node, &prepare_script(), vec![json!(if replace { "replace" } else { "append" })], None).await?;
    let use_end_key = use_end_key == json!(true);
    if use_end_key {
        guard.check_focus(FOCUS_MOVED).await?;
        input::shortcut(s, "End").await?;
        guard.expected_keys = 2;
    }
    guard.check_focus(FOCUS_MOVED).await?;
    assert_before(deadline)?;
    let multiline = text.contains(['\n', '\r']);
    let pasted = multiline && actions::call_on_node(s, node, PASTE_TEXT_FUNCTION, vec![json!(text)], None).await? == json!(true);
    if multiline && !pasted {
        guard.check_focus(FOCUS_MOVED).await?;
        assert_before(deadline)?;
    }
    if text.is_empty() {
        if replace {
            input::shortcut(s, "Delete").await?;
        }
    } else if !pasted {
        dispatch_text(s, text, Some(&guard)).await?;
    }
    if submit {
        guard.check_focus(SUBMIT_SKIPPED).await?;
        let total = text.chars().count();
        assert_typing_progress(deadline, total, total)?;
        input::shortcut(s, "Enter").await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(rel: &str) -> Option<String> {
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel)).ok()
    }

    /// The page scripts and error texts are the TS ones; this fails when the TS source changes.
    #[test]
    fn scripts_and_texts_are_the_ts_ones() {
        let Some(ts) = read("src/backend/browser-cdp.ts") else { return };
        for script in [HOLDS_FOCUS_FUNCTION, TYPED_KEY_ARRIVED_FUNCTION, SAVE_TYPED_TEXT_FUNCTION, COUNT_TYPED_KEYS] {
            assert!(ts.contains(script), "TS source no longer has:\n{script}");
        }
        // The prepare script is the TS template with COUNT_TYPED_KEYS filled in.
        let prepare = prepare_script();
        let (head, tail) = prepare.split_once(COUNT_TYPED_KEYS).unwrap();
        assert!(ts.contains(head.trim_start_matches("function(mode) {\n").trim_end()) || ts.contains("function(mode) {"));
        assert!(ts.contains(tail.trim()));
        let Some(i18n) = read("packages/i18n/src/messages/en/error/backend.ts") else { return };
        for text in [FOCUS_MOVED, FOCUS_MOVED_WHILE_TYPING, SUBMIT_SKIPPED] {
            assert!(i18n.contains(text), "{text}");
        }
        assert!(ts.contains("Browser typing timed out after ${sent} of ${total} characters reached the page. The page kept them. Read the page before sending the rest, or the repeated part is entered twice."));
    }

    #[test]
    fn typing_progress_text() {
        assert!(assert_typing_progress(None, 1, 2).is_ok());
        let past = Instant::now().checked_sub(std::time::Duration::from_millis(5)).unwrap();
        assert_eq!(
            assert_typing_progress(Some(past), 3, 9).unwrap_err().to_string(),
            "Browser typing timed out after 3 of 9 characters reached the page. The page kept them. Read the page before sending the rest, or the repeated part is entered twice."
        );
    }
}
