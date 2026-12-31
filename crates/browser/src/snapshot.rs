//! Port of src/backend/browser-cdp-snapshot.ts: bounded accessibility snapshot, drawn-only
//! fallback pass, frame documents, focus, page text wait, CSS and semantic target lookup.
//!
//! Iframe decision (D-iframe): the TS code reads a same-origin iframe twice when the frame's
//! `securityOrigin` string differs from its parent's (file:// pages, srcdoc, opaque origins):
//! once through `contentDocument` in the page world and once through a separate frame world. This port
//! reproduces that exactly, because the point of this crate is identical output to TS. On normal
//! http(s) pages the origin strings are equal for same-origin frames, so there is no duplicate;
//! true cross-origin frames throw on `contentDocument`, so they are read once through their own
//! world. See `69bec9a41:docs/rust-migration/browser-plan.md` ("Snapshot parity").
use crate::{
    Res,
    cdp::Cdp,
    err,
    scrub::{HIDDEN_VALUE, PageSecrets},
    text::{collapse, slice16, utf16_len},
};
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::collections::HashMap;

pub const MAX_ELEMENTS: usize = 200;
pub const MAX_CANDIDATES: usize = MAX_ELEMENTS * 2;
const MAX_SCANNED_TEXT: usize = 100_000;
pub const MAX_TEXT: usize = 20_000;
pub const MAX_SCANNED_NODES: usize = 10_000;
pub const MAX_TARGET_CANDIDATES: usize = 5;
pub(crate) const MAX_NAME: usize = 500;
pub(crate) const MAX_VALUE: usize = 2_000;
const MAX_FRAME_DOCUMENTS: usize = 12;
const MAX_SECRET_DOCUMENTS: usize = 64;
const SECRET_FIELDS_SCRIPT: &str = include_str!("secret_fields.js");
pub const MAX_SERIALIZED_BYTES: usize = 128 * 1024;
const BROWSER_URL_LIMIT: usize = 8_192;
pub(crate) const WORLD: &str = "codebot-browser-automation";

pub const ACTIONABLE_ROLES: &[&str] = &[
    "button",
    "checkbox",
    "combobox",
    "link",
    "listbox",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "radio",
    "searchbox",
    "slider",
    "spinbutton",
    "switch",
    "tab",
    "textbox",
    "treeitem",
];
const SVG_RESOURCE_TAGS: &str = r#"["clipPath","defs","filter","linearGradient","marker","mask","pattern","radialGradient","symbol"]"#;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Rule {
    Strict,
    Drawn,
    DrawnUsable,
}

fn skip_hidden(rule: Rule) -> String {
    let strict = rule == Rule::Strict;
    format!(
        r#"{{ acceptNode: node => {{
  if (node.nodeType !== 1) return NodeFilter.FILTER_ACCEPT;
  if (scanned >= {MAX_SCANNED_NODES}) return NodeFilter.FILTER_ACCEPT;
  let hidden = node.namespaceURI === 'http://www.w3.org/2000/svg' && {SVG_RESOURCE_TAGS}.includes(node.localName);
  hidden ||= Element.prototype.hasAttribute.call(node, 'hidden') || ({} && Element.prototype.hasAttribute.call(node, 'inert')) || ({strict} && String(node.getAttribute('aria-hidden')).toLowerCase() === 'true');
  if (!hidden) {{
    const style = node.ownerDocument.defaultView?.getComputedStyle(node);
    hidden = !style || style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse' || style.contentVisibility === 'hidden' || ({strict} && style.opacity === '0');
  }}
  if (hidden) {{
    scanned++;
    return NodeFilter.FILTER_REJECT;
  }}
  return NodeFilter.FILTER_ACCEPT;
}} }}"#,
        rule != Rule::Drawn
    )
}

fn roles_json() -> String {
    json!(ACTIONABLE_ROLES).to_string()
}

fn is_candidate_js() -> &'static str {
    r#"const isCandidate = node => {
      if (node.nodeType !== 1) return false;
      const explicitRole = (node.getAttribute('role') || '').trim().split(/\s+/)[0].toLowerCase();
      const tag = node.localName;
      const semantic = tag === 'button' || tag === 'summary' || (tag === 'a' && node.hasAttribute('href')) ||
        tag === 'select' || tag === 'textarea' || (tag === 'input' && node.type !== 'hidden') || node.isContentEditable;
      if (!semantic && !roles.has(explicitRole)) return false;
      return node.getClientRects().length > 0;
    };"#
}

pub fn actionable_expression(limit: usize, rule: Rule) -> String {
    format!(
        r#"(() => {{
    const roles = new Set({roles});
    const roots = [document];
    const seenRoots = new Set();
    const inView = [];
    const outside = [];
    let scanned = 0;
    const isInView = node => {{
      const view = node.ownerDocument.defaultView;
      const width = view?.innerWidth ?? 0;
      const height = view?.innerHeight ?? 0;
      return [...node.getClientRects()].some(rect => rect.bottom > 0 && rect.right > 0 && rect.top < height && rect.left < width);
    }};
    {is_candidate}
    const limit = {limit};
    while (roots.length && scanned < {MAX_SCANNED_NODES} && inView.length < limit) {{
      const root = roots.shift();
      if (!root || seenRoots.has(root)) continue;
      seenRoots.add(root);
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, {skip});
      let node;
      while ((node = walker.nextNode()) && scanned < {MAX_SCANNED_NODES} && inView.length < limit) {{
        scanned++;
        if (node.shadowRoot) roots.push(node.shadowRoot);
        if (node.localName === 'iframe' || node.localName === 'frame') {{
          try {{ if (node.contentDocument) roots.push(node.contentDocument); }} catch {{}}
        }}
        if (!isCandidate(node)) continue;
        if (isInView(node)) inView.push(node);
        else if (outside.length < limit) outside.push(node);
      }}
    }}
    return [...inView, ...outside].slice(0, limit);
  }})()"#,
        roles = roles_json(),
        is_candidate = is_candidate_js(),
        skip = skip_hidden(rule),
    )
}

fn summary_expression(max_text: usize, rule: Rule) -> String {
    format!(
        r#"(() => {{
        const maxNodes = {MAX_SCANNED_NODES};
        const maxText = {max_text};
        const roots = [document];
        const seen = new Set();
        const inView = {{ parts: [], chars: 0 }};
        const outside = {{ parts: [], chars: 0 }};
        let truncated = false;
        let scanned = 0;
        let hasVisualSurface = false;
        let hasFrame = false;
        const visibleRects = node => {{
          const range = node.ownerDocument.createRange();
          range.selectNodeContents(node);
          const rects = [...range.getClientRects()];
          return rects.length > 0 ? rects : null;
        }};
        while (roots.length && scanned < maxNodes) {{
          const root = roots.shift();
          if (!root || seen.has(root)) continue;
          seen.add(root);
          const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {skip});
          let node;
          while ((node = walker.nextNode()) && scanned < maxNodes) {{
            scanned++;
            if (node.nodeType === Node.TEXT_NODE) {{
              if (inView.chars >= maxText) {{
                truncated = true;
                continue;
              }}
              const parentTag = node.parentElement?.localName;
              if (parentTag === 'script' || parentTag === 'style' || parentTag === 'noscript' || parentTag === 'template') continue;
              const value = String(node.nodeValue || '').replace(/\s+/g, ' ').trim();
              if (!value) continue;
              const rects = visibleRects(node);
              if (!rects) continue;
              const view = node.ownerDocument.defaultView;
              const width = view?.innerWidth ?? 0;
              const height = view?.innerHeight ?? 0;
              const target = rects.some(rect => rect.bottom > 0 && rect.right > 0 && rect.top < height && rect.left < width) ? inView : outside;
              if (target.chars >= maxText) {{
                truncated = true;
                continue;
              }}
              const part = value.slice(0, maxText - target.chars);
              if (part.length < value.length) truncated = true;
              target.parts.push(part);
              target.chars += part.length + 1;
              continue;
            }}
            if (node.nodeType !== 1) continue;
            const tag = node.localName;
            if (tag === 'canvas' || tag === 'video') hasVisualSurface = true;
            if (tag === 'iframe' || tag === 'frame') {{
              hasFrame = true;
              try {{ if (node.contentDocument) roots.push(node.contentDocument); }} catch {{}}
            }}
            if (node.shadowRoot) roots.push(node.shadowRoot);
          }}
        }}
        if (scanned >= maxNodes) truncated = true;
        const text = [...inView.parts, ...outside.parts].join(' ');
        if (text.length > maxText) truncated = true;
        return {{ text: text.slice(0, maxText), truncated, hasVisualSurface, hasFrame, hasRoot: document.documentElement !== null }};
      }})()"#,
        skip = skip_hidden(rule),
    )
}

// ---------- value helpers (browser-cdp-values.ts) ----------

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

pub fn ax_value(v: &Value) -> String {
    match v.get("value") {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() < 1e15)
            .map(|f| format!("{}", f as i64))
            .unwrap_or_else(|| n.to_string()),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

pub(crate) fn is_gone(e: &str) -> bool {
    e.contains("Session with given id not found")
        || e.contains("Frame with the given frameId is not found")
}

pub fn text_matches(actual: &str, expected: &str, exact: bool) -> bool {
    let (l, r) = (actual.trim().to_lowercase(), expected.trim().to_lowercase());
    if exact { l == r } else { l.contains(&r) }
}

fn attrs(node: &Value) -> HashMap<String, String> {
    let raw: Vec<&str> = node["attributes"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    raw.chunks_exact(2)
        .map(|c| (c[0].to_lowercase(), c[1].to_string()))
        .collect()
}

pub fn fallback_role(node: &Value) -> String {
    let tag = {
        let t = s(&node["localName"]);
        if t.is_empty() {
            s(&node["nodeName"])
        } else {
            t
        }
    }
    .to_lowercase();
    let a = attrs(node);
    let role = a
        .get("role")
        .map(|r| r.split_whitespace().next().unwrap_or("").to_lowercase())
        .unwrap_or_default();
    if !role.is_empty() && role != "none" && role != "presentation" {
        return role;
    }
    let ty = a.get("type").map(String::as_str).unwrap_or("");
    match tag.as_str() {
        "button" | "summary" => "button".into(),
        "a" => "link".into(),
        "select" => if a.contains_key("multiple") {
            "listbox"
        } else {
            "combobox"
        }
        .into(),
        _ if tag == "textarea" || a.contains_key("contenteditable") => "textbox".into(),
        "input" => match ty {
            "checkbox" => "checkbox",
            "radio" => "radio",
            "range" => "slider",
            "number" => "spinbutton",
            "button" | "submit" | "reset" | "image" => "button",
            _ => "textbox",
        }
        .into(),
        _ => String::new(),
    }
}

pub fn control_identity(node: &Value, ax: Option<&Value>, visible: &str) -> (String, String) {
    if let Some(ax) = ax.filter(|a| a["ignored"] != json!(true)) {
        let r = ax_value(&ax["role"]).to_lowercase();
        return (
            if r.is_empty() { fallback_role(node) } else { r },
            slice16(&ax_value(&ax["name"]), 500),
        );
    }
    let a = attrs(node);
    let role = fallback_role(node);
    let value = if s(&node["localName"]) == "input" && role == "button" {
        a.get("value")
            .filter(|v| !v.is_empty())
            .or(a.get("alt"))
            .cloned()
            .unwrap_or_default()
    } else {
        String::new()
    };
    let name = [
        a.get("aria-label").cloned().unwrap_or_default(),
        visible.to_string(),
        value,
        a.get("placeholder").cloned().unwrap_or_default(),
        a.get("title").cloned().unwrap_or_default(),
    ]
    .into_iter()
    .find(|x| !x.is_empty())
    .unwrap_or_default();
    (role, slice16(&name, 500))
}

/// Same rules as `redactedMetadataUrl`: no credentials, query or hash; "" when not a URL.
pub fn redacted_url(value: &str) -> String {
    let Some((scheme, rest)) = value.split_once(':') else {
        return String::new();
    };
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        return String::new();
    }
    let cut = rest.find(['?', '#']).unwrap_or(rest.len());
    let mut body = rest[..cut].to_string();
    if let Some(after) = body.strip_prefix("//") {
        let end = after.find('/').unwrap_or(after.len());
        let (auth, path) = after.split_at(end);
        let host = auth.rsplit_once('@').map(|x| x.1).unwrap_or(auth);
        let path = if path.is_empty() && matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp") {
            "/"
        } else {
            path
        };
        body = format!("//{host}{path}");
    }
    let out = format!("{}:{body}", scheme.to_lowercase());
    out.chars().take(BROWSER_URL_LIMIT).collect()
}

// ---------- types ----------

#[derive(Clone, Debug, Default)]
pub struct Capture {
    pub session: Option<String>,
    pub target_id: Option<String>,
    pub url: Option<String>,
    /// A child (attached) target: errors while reading it are skipped, like `capture.sessionId` in TS.
    pub child: bool,
}

#[derive(Clone, Debug)]
pub struct TargetRecord {
    pub backend_node_id: i64,
    pub target_id: Option<String>,
    pub session: Option<String>,
    pub visible_text: String,
    pub drawn_only: bool,
    pub own_frame: bool,
    /// Role, name and tag the snapshot showed (TS `record.element`): the ref deadline re-check compares them.
    pub role: String,
    pub name: String,
    pub tag: String,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub text: String,
    pub truncated: bool,
    pub elements: Vec<Value>,
    pub targets: HashMap<String, TargetRecord>,
    pub has_visual_surface: bool,
    pub has_frame: bool,
    pub has_root: bool,
    pub fallback: bool,
}

impl Snapshot {
    /// The `BrowserSnapshot` fields this crate fills (url/title/diagnostics are added by the caller).
    pub fn to_json(&self) -> Value {
        json!({"text": self.text, "truncated": self.truncated, "elements": self.elements,
               "hasVisualSurface": self.has_visual_surface, "hasFrame": self.has_frame, "hasRoot": self.has_root, "fallback": self.fallback})
    }
}

// ---------- CDP helpers ----------

pub async fn frame_automation_context(cdp: &Cdp, frame_id: &str, sess: Option<&str>) -> Res<i64> {
    let w = cdp
        .send(
            "Page.createIsolatedWorld",
            json!({"frameId": frame_id, "worldName": WORLD, "grantUniveralAccess": false}),
            sess,
        )
        .await?;
    match w["executionContextId"].as_i64() {
        Some(c) if c != 0 => Ok(c),
        _ => err("The browser automation world is unavailable."),
    }
}

pub async fn automation_context(cdp: &Cdp, sess: Option<&str>) -> Res<i64> {
    let tree = cdp.send("Page.getFrameTree", json!({}), sess).await?;
    let id = s(&tree["frameTree"]["frame"]["id"]);
    if id.is_empty() {
        return err("The browser automation world has no frame.");
    }
    frame_automation_context(cdp, &id, sess).await
}

pub fn frame_ids(tree: &Value) -> Vec<String> {
    let mut ids = vec![];
    let mut pending = std::collections::VecDeque::from([tree["frameTree"].clone()]);
    while let Some(t) = pending.pop_front() {
        let id = s(&t["frame"]["id"]);
        if !id.is_empty() {
            ids.push(id);
        }
        if let Some(c) = t["childFrames"].as_array() {
            pending.extend(c.iter().cloned());
        }
    }
    ids
}

/// Frames whose security origin differs from their parent get their own world (see module docs).
async fn frame_document_contexts(cdp: &Cdp, sess: Option<&str>, limit: usize) -> Res<Vec<i64>> {
    if limit == 0 {
        return Ok(vec![]);
    }
    let tree = cdp.send("Page.getFrameTree", json!({}), sess).await?;
    let ft = &tree["frameTree"];
    let mut frames: Vec<String> = vec![];
    let mut pending: std::collections::VecDeque<(Value, String)> = ft["childFrames"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| (c.clone(), s(&ft["frame"]["securityOrigin"])))
        .collect();
    while let Some((child, parent_origin)) = pending.pop_front() {
        if frames.len() >= limit {
            break;
        }
        let id = s(&child["frame"]["id"]);
        let origin = s(&child["frame"]["securityOrigin"]);
        if !id.is_empty() && origin != parent_origin {
            frames.push(id);
        }
        if let Some(c) = child["childFrames"].as_array() {
            pending.extend(c.iter().map(|x| (x.clone(), origin.clone())));
        }
    }
    let mut ctxs = vec![];
    for f in frames {
        if let Ok(c) = frame_automation_context(cdp, &f, sess).await {
            ctxs.push(c);
        }
    }
    Ok(ctxs)
}

pub(crate) async fn secret_contexts(cdp: &Cdp, sess: Option<&str>) -> Res<Vec<i64>> {
    let mut contexts = vec![automation_context(cdp, sess).await?];
    contexts.extend(frame_document_contexts(cdp, sess, MAX_SECRET_DOCUMENTS).await?);
    Ok(contexts)
}

pub(crate) async fn secret_values(cdp: &Cdp, sess: Option<&str>, ctx: i64) -> Res<PageSecrets> {
    let read = cdp.send("Runtime.evaluate", json!({"expression": SECRET_FIELDS_SCRIPT, "contextId": ctx, "returnByValue": true}), sess).await?;
    if let Some(ex) = read.get("exceptionDetails") {
        return err(exception_text(ex));
    }
    let found = &read["result"]["value"];
    let texts = |key: &str| -> Res<Vec<String>> {
        let list = found[key].as_array().ok_or("The secret fields of the page could not be read.")?;
        Ok(list.iter().filter_map(|value| value.as_str().map(String::from)).collect())
    };
    Ok(PageSecrets { values: texts("values")?, codes: texts("codes")?, filled: found["filled"] == json!(true), shown: found["shown"] == json!(true) })
}

struct Summary {
    text: String,
    truncated: bool,
    has_visual_surface: bool,
    has_frame: bool,
    has_root: bool,
}

async fn page_summary(
    cdp: &Cdp,
    sess: Option<&str>,
    max_text: usize,
    drawn_only: bool,
    ctx: Option<i64>,
) -> Res<Summary> {
    let ctx = match ctx {
        Some(c) => c,
        None => automation_context(cdp, sess).await?,
    };
    let r = cdp
        .send("Runtime.evaluate", json!({"expression": summary_expression(max_text, if drawn_only { Rule::Drawn } else { Rule::Strict }), "contextId": ctx, "returnByValue": true}), sess)
        .await?;
    let v = &r["result"]["value"];
    Ok(Summary {
        text: s(&v["text"]),
        truncated: v["truncated"] == json!(true),
        has_visual_surface: v["hasVisualSurface"] == json!(true),
        has_frame: v["hasFrame"] == json!(true),
        has_root: v["hasRoot"] != json!(false),
    })
}

struct Candidate {
    secret: Option<bool>,
    backend_node_id: i64,
    node: Value,
    ax: Value,
    role: String,
    name: String,
    visible_text: String,
}

/// Object ids of a returned array (`Runtime.getProperties`), in index order.
async fn collection_ids(
    cdp: &Cdp,
    collection_id: &str,
    sess: Option<&str>,
    cap: usize,
) -> Res<Vec<String>> {
    let props = cdp
        .send(
            "Runtime.getProperties",
            json!({"objectId": collection_id, "ownProperties": true}),
            sess,
        )
        .await?;
    let mut items: Vec<(u64, String)> = props["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| Some((s(&d["name"]).parse().ok()?, s(&d["value"]["objectId"]))))
        .filter(|(_, id)| !id.is_empty())
        .collect();
    items.sort();
    Ok(items.into_iter().map(|x| x.1).take(cap).collect())
}

pub(crate) async fn release_all(cdp: &Cdp, sess: Option<&str>, ids: &[String]) {
    join_all(
        ids.iter()
            .map(|o| cdp.send("Runtime.releaseObject", json!({"objectId": o}), sess)),
    )
    .await;
}

async fn collect_actionable(
    cdp: &Cdp,
    sess: Option<&str>,
    limit: usize,
    drawn_only: bool,
    ctx: Option<i64>,
) -> Res<Vec<Candidate>> {
    let (a, b) = tokio::join!(
        cdp.send("DOM.enable", json!({}), sess),
        cdp.send("Accessibility.enable", json!({}), sess)
    );
    a?;
    b?;
    let ctx = match ctx {
        Some(c) => c,
        None => automation_context(cdp, sess).await?,
    };
    secret_values(cdp, sess, ctx).await?;
    let coll = cdp
        .send("Runtime.evaluate", json!({"expression": actionable_expression(MAX_CANDIDATES, if drawn_only { Rule::DrawnUsable } else { Rule::Strict }), "contextId": ctx, "returnByValue": false}), sess)
        .await?;
    if let Some(ex) = coll.get("exceptionDetails") {
        return err(exception_text(ex));
    }
    let coll_id = s(&coll["result"]["objectId"]);
    let mut results: Vec<Candidate> = vec![];
    if coll_id.is_empty() {
        return Ok(results);
    }
    let ids = match collection_ids(cdp, &coll_id, sess, MAX_CANDIDATES).await {
        Ok(ids) => ids,
        Err(error) => {
            release_all(cdp, sess, &[coll_id]).await;
            return Err(error);
        }
    };
    for batch in ids.chunks(MAX_ELEMENTS) {
        if results.len() >= limit {
            break;
        }
        let resolved = join_all(batch.iter().map(|oid| async move {
            let (d, a, t) = tokio::join!(
                cdp.send("DOM.describeNode", json!({"objectId": oid, "depth": 0}), sess),
                cdp.send("Accessibility.getPartialAXTree", json!({"objectId": oid, "fetchRelatives": false}), sess),
                cdp.send(
                    "Runtime.callFunctionOn",
                    json!({"objectId": oid, "returnByValue": true,
                      "functionDeclaration": "function() { const secrets = globalThis.__codebotSecrets; return { text: String(this.innerText ?? this.textContent ?? '').replace(/\\s+/g, ' ').trim().slice(0, 500), secret: secrets.isSecret(this) ? secrets.filled(this) : null }; }"}),
                    sess
                )
            );
            (d, a, t)
        }))
        .await;
        let mut out = vec![];
        for (d, a, t) in resolved {
            let (Ok(d), Ok(a), Ok(t)) = (d, a, t) else {
                continue;
            };
            let node = d["node"].clone();
            let bid = node["backendNodeId"].as_i64().unwrap_or(0);
            if bid == 0 {
                continue;
            }
            let ax_nodes = a["nodes"].as_array().cloned().unwrap_or_default();
            let ax = ax_nodes
                .iter()
                .find(|n| n["backendDOMNodeId"].as_i64() == Some(bid))
                .or(ax_nodes.first())
                .cloned();
            if !drawn_only && ax.as_ref().is_none_or(|x| x["ignored"] == json!(true)) {
                continue;
            }
            let own = &t["result"]["value"];
            if !own.is_object() {
                continue;
            }
            let visible = s(&own["text"]);
            let (role, name) = control_identity(&node, ax.as_ref(), &visible);
            if !ACTIONABLE_ROLES.contains(&role.as_str()) {
                continue;
            }
            out.push(Candidate {
                secret: own["secret"].as_bool(),
                backend_node_id: bid,
                node,
                ax: ax.unwrap_or_else(|| json!({})),
                role,
                name,
                visible_text: visible,
            });
        }
        let room = limit.saturating_sub(results.len());
        results.extend(out.into_iter().take(room));
    }
    let mut all = ids;
    all.push(coll_id);
    release_all(cdp, sess, &all).await;
    Ok(results)
}

fn exception_text(ex: &Value) -> String {
    let d = s(&ex["exception"]["description"]);
    if !d.is_empty() {
        d
    } else if !s(&ex["text"]).is_empty() {
        s(&ex["text"])
    } else {
        "Unknown page error".into()
    }
}

// ---------- snapshot ----------

async fn collect_pass(
    cdp: &Cdp,
    captures: &[Capture],
    revision: u64,
    include_text: bool,
    drawn_only: bool,
) -> Res<Snapshot> {
    let mut targets = HashMap::new();
    let mut elements: Vec<Value> = vec![];
    let mut text_parts: Vec<String> = vec![];
    let mut text_len = 0usize;
    let mut has_visual = false;
    let mut has_frame = captures.len() > 1;
    let mut has_root = true;
    let mut truncated = false;
    let mut documents: Vec<(&Capture, Option<i64>)> = vec![];
    let mut budget = MAX_FRAME_DOCUMENTS;
    for c in captures {
        documents.push((c, None));
        let frames = frame_document_contexts(cdp, c.session.as_deref(), budget)
            .await
            .unwrap_or_default();
        budget = budget.saturating_sub(frames.len());
        documents.extend(frames.into_iter().map(|x| (c, Some(x))));
    }
    for (cap, ctx) in documents {
        let sess = cap.session.as_deref();
        if include_text {
            let remaining = MAX_TEXT.saturating_sub(text_len);
            if let Ok(sum) = page_summary(cdp, sess, remaining, drawn_only, ctx).await {
                if !sum.text.is_empty() {
                    text_len += utf16_len(&sum.text);
                    text_parts.push(sum.text);
                }
                truncated |= sum.truncated;
                has_visual |= sum.has_visual_surface;
                has_frame |= sum.has_frame;
                if !cap.child && ctx.is_none() {
                    has_root = sum.has_root;
                }
            }
        }
        let remaining = MAX_ELEMENTS.saturating_sub(elements.len());
        if remaining == 0 {
            continue;
        }
        let found = collect_actionable(cdp, sess, remaining, drawn_only, ctx).await;
        let candidates = match found {
            Ok(c) => c,
            Err(e) if cap.child || ctx.is_some() => {
                let _ = e;
                vec![]
            }
            Err(e) => return Err(e),
        };
        for cand in candidates {
            let states: Vec<String> = cand.ax["properties"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| {
                    [
                        "checked", "disabled", "expanded", "focused", "pressed", "readonly",
                        "required", "selected",
                    ]
                    .contains(&s(&p["name"]).as_str())
                })
                .map(|p| format!("{}:{}", s(&p["name"]), ax_value(&p["value"])))
                .collect();
            let frame_id = {
                let f = s(&cand.node["frameId"]);
                if f.is_empty() {
                    cap.target_id.clone().unwrap_or_default()
                } else {
                    f
                }
            };
            let rf = format!(
                "{revision}:{}:{}",
                cap.target_id.as_deref().unwrap_or("main"),
                cand.backend_node_id
            );
            let tag = {
                let t = s(&cand.node["localName"]);
                if t.is_empty() {
                    s(&cand.node["nodeName"])
                } else {
                    t
                }
            }
            .to_lowercase();
            let value = match cand.secret {
                Some(true) => HIDDEN_VALUE.to_string(),
                Some(false) => String::new(),
                None => slice16(&ax_value(&cand.ax["value"]), MAX_VALUE),
            };
            let disabled = states.iter().any(|x| x == "disabled:true");
            elements.push(json!({
                "ref": rf, "role": cand.role, "name": cand.name,
                "description": slice16(&ax_value(&cand.ax["description"]), 500), "tag": tag,
                "value": if value.is_empty() { Value::Null } else { json!(value) },
                "states": states, "disabled": disabled, "bounds": Value::Null,
                "frame": if frame_id.is_empty() { Value::Null } else { json!({"id": frame_id, "url": redacted_url(cap.url.as_deref().unwrap_or(""))}) },
            }));
            targets.insert(
                rf,
                TargetRecord {
                    backend_node_id: cand.backend_node_id,
                    target_id: cap.target_id.clone(),
                    session: cap.session.clone(),
                    visible_text: cand.visible_text,
                    drawn_only,
                    own_frame: ctx.is_some(),
                    role: cand.role.clone(),
                    name: cand.name.clone(),
                    tag: tag.clone(),
                },
            );
            if elements.len() >= MAX_ELEMENTS {
                break;
            }
        }
    }
    let text = collapse(&text_parts.join(" "));
    let over = utf16_len(&text) > MAX_TEXT;
    Ok(Snapshot {
        text: slice16(&text, MAX_TEXT),
        truncated: truncated || over || elements.len() >= MAX_ELEMENTS,
        elements,
        targets,
        has_visual_surface: has_visual,
        has_frame,
        has_root,
        fallback: false,
    })
}

/// `collectBoundedSnapshot`: strict pass, then the drawn-only pass when the page showed nothing.
pub async fn collect(
    cdp: &Cdp,
    captures: &[Capture],
    revision: u64,
    include_text: bool,
) -> Res<Snapshot> {
    let strict = collect_pass(cdp, captures, revision, include_text, false).await?;
    if !include_text || !strict.elements.is_empty() || !strict.text.is_empty() {
        return Ok(strict);
    }
    let mut second = collect_pass(cdp, captures, revision, include_text, true).await?;
    second.fallback = true;
    Ok(second)
}

/// `boundSerializedSnapshot` for the JSON this crate returns: shrink text, then elements.
pub fn bound_serialized(snap: &mut Snapshot) -> Res<()> {
    loop {
        let bytes = snap.to_json().to_string().len();
        if bytes <= MAX_SERIALIZED_BYTES {
            return Ok(());
        }
        if !snap.text.is_empty() {
            snap.truncated = true;
            let excess = bytes - MAX_SERIALIZED_BYTES;
            let keep = utf16_len(&snap.text).saturating_sub(excess.max(1));
            snap.text = slice16(&snap.text, keep);
        } else if !snap.elements.is_empty() {
            snap.elements.pop();
            snap.truncated = true;
        } else {
            return err("Browser snapshot exceeds its serialized size limit.");
        }
    }
}

// ---------- focus, text wait, target lookup ----------

pub async fn collect_focus(cdp: &Cdp, sess: Option<&str>) -> Res<Option<Value>> {
    let ctx = automation_context(cdp, sess).await?;
    let r = cdp
        .send(
            "Runtime.evaluate",
            json!({"expression": r#"(() => {
        let node = document.activeElement;
        let inFrame = false;
        for (let depth = 0; depth < 10 && node; depth += 1) {
          const shadowed = node.shadowRoot?.activeElement;
          if (shadowed) { node = shadowed; continue; }
          let nested = null;
          try { nested = node.contentDocument?.activeElement ?? null; } catch {}
          if (!nested) break;
          inFrame = true;
          node = nested;
        }
        if (!node) return null;
        const tag = node.localName || '';
        const label = node.getAttribute?.('aria-label') || node.getAttribute?.('placeholder') || node.id || '';
        return {
          tag,
          role: node.getAttribute?.('role') || null,
          name: String(label).slice(0, 500),
          editable: node.isContentEditable === true || ['input', 'textarea', 'select'].includes(tag),
          inFrame,
        };
      })()"#, "contextId": ctx, "returnByValue": true}),
            sess,
        )
        .await?;
    let v = &r["result"]["value"];
    if !v.is_object() {
        return Ok(None);
    }
    Ok(Some(
        json!({"tag": s(&v["tag"]), "role": v["role"].as_str().filter(|x| !x.is_empty()), "name": s(&v["name"]),
        "editable": v["editable"] == json!(true), "inFrame": v["inFrame"] == json!(true)}),
    ))
}

/// True when the visible page text contains `needle` (scan limited to `budget_ms`).
pub async fn page_contains_text(
    cdp: &Cdp,
    sess: Option<&str>,
    needle: &str,
    budget_ms: u64,
    child: bool,
) -> Res<bool> {
    let ctx = match automation_context(cdp, sess).await {
        Ok(c) => c,
        Err(e) if child && is_gone(&e.to_string()) => return Ok(false),
        Err(e) => return Err(e),
    };
    let expr = format!(
        r#"(() => {{
          const needle = {needle};
          const scanDeadline = performance.now() + {budget};
          const roots = [document];
          const seen = new Set();
          let combined = '';
          let chars = 0;
          let scanned = 0;
          const isVisibleText = node => {{
            const range = node.ownerDocument.createRange();
            range.selectNodeContents(node);
            return range.getClientRects().length > 0;
          }};
          while (roots.length && scanned < {MAX_SCANNED_NODES} && chars < {MAX_SCANNED_TEXT}) {{
            if (performance.now() >= scanDeadline) return {{ matched: false, expired: true }};
            const root = roots.shift();
            if (!root || seen.has(root)) continue;
            seen.add(root);
            const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {skip});
            let node;
            while ((node = walker.nextNode()) && scanned < {MAX_SCANNED_NODES}) {{
              if (performance.now() >= scanDeadline) return {{ matched: false, expired: true }};
              scanned++;
              if (node.nodeType === Node.TEXT_NODE) {{
                const parentTag = node.parentElement?.localName;
                if (parentTag === 'script' || parentTag === 'style' || parentTag === 'noscript' || parentTag === 'template') continue;
                if (!isVisibleText(node)) continue;
                const value = String(node.nodeValue || '').replace(/\s+/g, ' ').trim();
                if (value) {{
                  const part = value.slice(0, Math.max(0, {MAX_SCANNED_TEXT} - chars));
                  combined += (combined ? ' ' : '') + part;
                  chars += part.length + 1;
                  if (combined.includes(needle)) return {{ matched: true, expired: false }};
                }}
                continue;
              }}
              if (node.nodeType !== 1) continue;
              if ((node.localName === 'iframe' || node.localName === 'frame')) {{
                try {{ if (node.contentDocument) roots.push(node.contentDocument); }} catch {{}}
              }}
              if (node.shadowRoot) roots.push(node.shadowRoot);
            }}
          }}
          return {{ matched: combined.includes(needle), expired: false }};
        }})()"#,
        needle = json!(needle),
        budget = budget_ms.max(1),
        skip = skip_hidden(Rule::Strict),
    );
    let r = cdp
        .send(
            "Runtime.evaluate",
            json!({"expression": expr, "contextId": ctx, "returnByValue": true}),
            sess,
        )
        .await;
    let Ok(r) = r else { return Ok(false) };
    let v = &r["result"]["value"];
    if v["expired"] == json!(true) {
        return err("Browser wait condition timed out.");
    }
    Ok(v["matched"] == json!(true))
}

/// Elements matching a CSS selector across shadow roots and same-origin frames (object ids; release them).
pub async fn css_matches(
    cdp: &Cdp,
    sess: Option<&str>,
    selector: &str,
    limit: usize,
) -> Res<Vec<String>> {
    let ctx = automation_context(cdp, sess).await?;
    let expr = format!(
        r#"(() => {{
        const selector = {sel};
        const roots = [document];
        const seen = new Set();
        const matches = [];
        let scanned = 0;
        let truncated = false;
        while (roots.length && matches.length < {limit}) {{
          const root = roots.shift();
          if (!root || seen.has(root)) continue;
          seen.add(root);
          for (const node of root.querySelectorAll(selector)) {{
            matches.push(node);
            if (matches.length >= {limit}) break;
          }}
          if (truncated || matches.length >= {limit}) continue;
          const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
          let node;
          while ((node = walker.nextNode())) {{
            if (scanned >= {MAX_SCANNED_NODES}) {{
              truncated = true;
              break;
            }}
            scanned++;
            if (node.localName === 'iframe' || node.localName === 'frame') {{
              try {{ if (node.contentDocument) roots.push(node.contentDocument); }} catch {{}}
            }}
            if (node.shadowRoot) roots.push(node.shadowRoot);
          }}
        }}
        if (truncated && matches.length === 0) throw new Error('CSS selector uniqueness scan exceeded the safe node limit.');
        return matches;
      }})()"#,
        sel = json!(selector),
    );
    let c = cdp
        .send(
            "Runtime.evaluate",
            json!({"expression": expr, "contextId": ctx, "returnByValue": false}),
            sess,
        )
        .await?;
    if let Some(ex) = c.get("exceptionDetails") {
        return err(exception_text(ex));
    }
    let id = s(&c["result"]["objectId"]);
    if id.is_empty() {
        return Ok(vec![]);
    }
    let ids = collection_ids(cdp, &id, sess, limit).await;
    release_all(cdp, sess, &[id]).await;
    ids
}

#[derive(Clone, Debug, PartialEq)]
pub struct SemanticMatch {
    pub backend_node_id: i64,
    pub role: String,
    pub name: String,
}

pub enum SemanticTarget<'a> {
    Role {
        role: &'a str,
        name: Option<&'a str>,
        exact: bool,
    },
    Text {
        text: &'a str,
        exact: bool,
    },
}

/// AX-tree lookup by role+name or text, over every frame of the page.
pub async fn semantic_ax_matches(
    cdp: &Cdp,
    sess: Option<&str>,
    target: &SemanticTarget<'_>,
    allow_non_actionable_role: bool,
    limit: usize,
) -> Res<Vec<SemanticMatch>> {
    cdp.send("Accessibility.enable", json!({}), sess).await?;
    let mut matches = vec![];
    let mut seen = std::collections::HashSet::new();
    let tree = cdp.send("Page.getFrameTree", json!({}), sess).await?;
    let ids = frame_ids(&tree);
    for (i, frame_id) in ids.iter().enumerate() {
        let t = match cdp
            .send(
                "Accessibility.getFullAXTree",
                json!({"frameId": frame_id}),
                sess,
            )
            .await
        {
            Ok(t) => t,
            Err(e) if i > 0 && is_gone(&e.to_string()) => json!({"nodes": []}),
            Err(e) => return Err(e),
        };
        for node in t["nodes"].as_array().into_iter().flatten() {
            if node["ignored"] == json!(true) {
                continue;
            }
            let bid = node["backendDOMNodeId"].as_i64().unwrap_or(0);
            let role = ax_value(&node["role"]).to_lowercase();
            if bid == 0 || !seen.insert(bid) {
                continue;
            }
            let name = slice16(&ax_value(&node["name"]), 500);
            let description = slice16(&ax_value(&node["description"]), 500);
            let hit = match target {
                SemanticTarget::Role {
                    role: want,
                    name: wn,
                    exact,
                } => {
                    (allow_non_actionable_role || ACTIONABLE_ROLES.contains(&role.as_str()))
                        && role == want.to_lowercase()
                        && wn.is_none_or(|n| n.is_empty() || text_matches(&name, n, *exact))
                }
                SemanticTarget::Text { text, exact } => {
                    ACTIONABLE_ROLES.contains(&role.as_str())
                        && [&name, &description]
                            .iter()
                            .any(|v| text_matches(v, text, *exact))
                }
            };
            if !hit {
                continue;
            }
            matches.push(SemanticMatch {
                backend_node_id: bid,
                role,
                name,
            });
            if matches.len() >= limit {
                return Ok(matches);
            }
        }
    }
    Ok(matches)
}

/// Ambiguity text for the model: one entry per backend node, `None` when the node could not be resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct TargetCandidateText {
    pub tag: String,
    pub text: String,
    pub item: String,
}

const MAX_CANDIDATE_TEXT: usize = 120;
const MAX_CANDIDATE_ITEM_TEXT: usize = 200;
const MAX_CANDIDATE_PEERS: usize = 500;

/// Port of `visibleTextObjectMatches`: visible actionable elements whose text matches (object ids; the caller releases them).
pub async fn visible_text_object_matches(
    cdp: &Cdp,
    sess: Option<&str>,
    text: &str,
    exact: bool,
    limit: usize,
) -> Res<Vec<String>> {
    let ctx = automation_context(cdp, sess).await?;
    let expr = r#"(() => {
        const roles = new Set(__ROLES__);
        const needle = __NEEDLE__;
        const exact = __EXACT__;
        const roots = [document];
        const seenRoots = new Set();
        const matches = [];
        let scanned = 0;
        let truncated = false;
        __IS_CANDIDATE__
        while (roots.length && matches.length < __LIMIT__) {
          if (scanned >= __SCANNED__) {
            truncated = true;
            break;
          }
          const root = roots.shift();
          if (!root || seenRoots.has(root)) continue;
          seenRoots.add(root);
          const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT, __SKIP__);
          while (matches.length < __LIMIT__) {
            const node = walker.nextNode();
            if (!node) break;
            if (scanned >= __SCANNED__) {
              truncated = true;
              break;
            }
            scanned++;
            if (node.shadowRoot) roots.push(node.shadowRoot);
            if (node.localName === 'iframe' || node.localName === 'frame') {
              try { if (node.contentDocument) roots.push(node.contentDocument); } catch {}
            }
            if (!isCandidate(node)) continue;
            const value = String(node.innerText ?? node.textContent ?? '').replace(/\s+/g, ' ').trim().toLocaleLowerCase();
            if (exact ? value === needle : value.includes(needle)) matches.push(node);
          }
          if (truncated) break;
        }
        if (truncated && matches.length < 2) throw new Error('Semantic target uniqueness scan exceeded the safe node limit.');
        return matches;
      })()"#
        .replace("__ROLES__", &roles_json())
        .replace("__NEEDLE__", &json!(text.trim().to_lowercase()).to_string())
        .replace("__EXACT__", if exact { "true" } else { "false" })
        .replace("__IS_CANDIDATE__", is_candidate_js())
        .replace("__LIMIT__", &limit.to_string())
        .replace("__SCANNED__", &MAX_SCANNED_NODES.to_string())
        .replace("__SKIP__", &skip_hidden(Rule::Strict));
    let c = cdp
        .send(
            "Runtime.evaluate",
            json!({"expression": expr, "contextId": ctx, "returnByValue": false}),
            sess,
        )
        .await?;
    if let Some(ex) = c.get("exceptionDetails") {
        return err(exception_text(ex));
    }
    let id = s(&c["result"]["objectId"]);
    if id.is_empty() {
        return Ok(vec![]);
    }
    let ids = collection_ids(cdp, &id, sess, limit).await;
    release_all(cdp, sess, &[id]).await;
    ids
}

/// Port of `describeTargetCandidates`: own text plus the text of the enclosing list item for each node.
pub async fn describe_target_candidates(
    cdp: &Cdp,
    sess: Option<&str>,
    backend_node_ids: &[i64],
) -> Res<Vec<Option<TargetCandidateText>>> {
    let ctx = automation_context(cdp, sess).await?;
    let mut object_ids: Vec<String> = vec![];
    for id in backend_node_ids {
        let r = cdp
            .send(
                "DOM.resolveNode",
                json!({"backendNodeId": id, "executionContextId": ctx}),
                sess,
            )
            .await
            .unwrap_or(Value::Null);
        object_ids.push(s(&r["object"]["objectId"]));
    }
    let resolved: Vec<String> = object_ids
        .iter()
        .filter(|x| !x.is_empty())
        .cloned()
        .collect();
    let result: Res<Vec<TargetCandidateText>> = async {
        let Some(first) = resolved.first() else {
            return Ok(vec![]);
        };
        let f = r#"function(...nodes) {
          const clean = (value) => String(value ?? '').replace(/\s+/g, ' ').trim();
          const rendered = (element) =>
            element.checkVisibility ? element.checkVisibility() : element.getClientRects().length > 0;
          return nodes.map((node) => {
            if (!rendered(node)) return { tag: node.localName, text: '', item: '' };
            const text = clean(node.innerText);
            const own = clean(node.textContent);
            const twins = new Map();
            const isTwin = (peer) => {
              let known = twins.get(peer);
              if (known === undefined) {
                known = peer !== node && peer.childElementCount === node.childElementCount && clean(peer.textContent) === own;
                twins.set(peer, known);
              }
              return known;
            };
            const holdsTwin = (parent) => {
              const peers = parent.getElementsByTagName(node.localName);
              for (let index = 0; index < peers.length && index < __PEERS__; index++) {
                if (isTwin(peers[index])) return true;
              }
              return false;
            };
            let item = '';
            for (let parent = node.parentElement, depth = 0; parent && depth < 8; parent = parent.parentElement, depth++) {
              if (nodes.some((other) => other !== node && parent.contains(other)) || holdsTwin(parent)) break;
              const parentText = clean(parent.innerText);
              if (parentText.length > __ITEM__) {
                if (!item) item = parentText;
                break;
              }
              if (parentText.length > text.length) item = parentText;
            }
            return { tag: node.localName, text: text.slice(0, __TEXT__), item: item.slice(0, __ITEM__) };
          });
        }"#
            .replace("__PEERS__", &MAX_CANDIDATE_PEERS.to_string())
            .replace("__ITEM__", &MAX_CANDIDATE_ITEM_TEXT.to_string())
            .replace("__TEXT__", &MAX_CANDIDATE_TEXT.to_string());
        let r = cdp
            .send(
                "Runtime.callFunctionOn",
                json!({"objectId": first, "functionDeclaration": f,
                       "arguments": resolved.iter().map(|o| json!({"objectId": o})).collect::<Vec<_>>(),
                       "returnByValue": true}),
                sess,
            )
            .await?;
        Ok(r["result"]["value"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| TargetCandidateText {
                tag: s(&v["tag"]),
                text: s(&v["text"]),
                item: s(&v["item"]),
            })
            .collect())
    }
    .await;
    release_all(cdp, sess, &resolved).await;
    let described = result?;
    let mut next = described.into_iter();
    Ok(object_ids
        .iter()
        .map(|o| if o.is_empty() { None } else { next.next() })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_redaction() {
        assert_eq!(
            redacted_url("https://u:p@Example.com/a/b?x=1#h"),
            "https://Example.com/a/b"
        );
        assert_eq!(redacted_url("https://example.com"), "https://example.com/");
        assert_eq!(redacted_url("about:blank"), "about:blank");
        assert_eq!(redacted_url("not a url"), "");
        assert_eq!(redacted_url(""), "");
    }

    #[test]
    fn identity_and_roles() {
        let node = json!({"localName": "input", "attributes": ["type", "submit", "value", "Go"]});
        assert_eq!(fallback_role(&node), "button");
        let (r, n) = control_identity(&node, None, "");
        assert_eq!((r.as_str(), n.as_str()), ("button", "Go"));
        let ax = json!({"role": {"value": "Link"}, "name": {"value": "Home"}});
        assert_eq!(
            control_identity(&node, Some(&ax), ""),
            ("link".into(), "Home".into())
        );
        let ignored = json!({"ignored": true});
        assert_eq!(
            control_identity(&json!({"localName":"a"}), Some(&ignored), "text").0,
            "link"
        );
    }

    #[test]
    fn ax_value_formats_like_js() {
        assert_eq!(ax_value(&json!({"type":"integer","value": 3.0})), "3");
        assert_eq!(ax_value(&json!({"value": true})), "true");
        assert_eq!(ax_value(&json!({"value": null})), "");
    }

    #[test]
    fn hidden_rule_flags() {
        let strict = skip_hidden(Rule::Strict);
        assert!(strict.contains(
            "(true && Element.prototype.hasAttribute.call(node, 'inert')) || (true && String"
        ));
        let drawn = skip_hidden(Rule::Drawn);
        assert!(drawn.contains("(false && Element.prototype.hasAttribute.call(node, 'inert'))"));
        let usable = skip_hidden(Rule::DrawnUsable);
        assert!(usable.contains(
            "(true && Element.prototype.hasAttribute.call(node, 'inert')) || (false && String"
        ));
    }

    #[test]
    fn frame_ids_breadth_first() {
        let t = json!({"frameTree": {"frame": {"id": "a"}, "childFrames": [{"frame": {"id": "b"}, "childFrames": [{"frame": {"id": "d"}}]}, {"frame": {"id": "c"}}]}});
        assert_eq!(frame_ids(&t), vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn bound_serialized_trims_text_then_elements() {
        let mut sn = Snapshot {
            text: "x".repeat(200_000),
            truncated: false,
            elements: vec![],
            targets: HashMap::new(),
            has_visual_surface: false,
            has_frame: false,
            has_root: true,
            fallback: false,
        };
        bound_serialized(&mut sn).unwrap();
        assert!(sn.truncated && sn.to_json().to_string().len() <= MAX_SERIALIZED_BYTES);
    }
}
