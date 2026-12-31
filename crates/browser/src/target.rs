//! Action targets (TS `BrowserTarget`) and their lookup: `#resolveTargetEffect` of browser-cdp.ts.
//!
//! A target is an element ref of the last snapshot, a viewport point, a CSS selector, an accessibility
//! role (+ name) or visible text, the last three with an optional `nth`. The lookup order, the
//! ambiguity / no-match / nth texts and the frame handling (the page, then every attached frame
//! process, in attach order) are the TS ones, byte for byte.
use crate::{
    Res, actions, err, input::Sess,
    snapshot::{self, Capture, MAX_TARGET_CANDIDATES, SemanticTarget, TargetCandidateText},
    tab::Tab,
    text::slice16,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::Instant;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// `<revision>:<target|main>:<backendNodeId>` of the last snapshot.
    Ref(String),
    Point { x: f64, y: f64 },
    Css { selector: String, nth: Option<usize> },
    Role { role: String, name: Option<String>, exact: bool, nth: Option<usize> },
    Text { text: String, exact: bool, nth: Option<usize> },
}

fn nth_text(nth: Option<usize>) -> String {
    nth.map(|n| format!(" nth={n}")).unwrap_or_default()
}

impl Target {
    /// TS `describeBrowserTarget`.
    pub fn describe(&self) -> String {
        match self {
            Target::Ref(r) => {
                let rev = r.split(':').next().unwrap_or("0");
                format!("ref {r}@{rev}")
            }
            Target::Role { role, name, nth, .. } => format!(
                "role {role}{}{}",
                name.as_deref().filter(|n| !n.is_empty()).map(|n| format!(" \u{201c}{n}\u{201d}")).unwrap_or_default(),
                nth_text(*nth)
            ),
            Target::Text { text, nth, .. } => format!("text \u{201c}{text}\u{201d}{}", nth_text(*nth)),
            Target::Css { selector, nth } => format!("css {selector}{}", nth_text(*nth)),
            Target::Point { x, y } => format!("point {x},{y}"),
        }
    }

    /// A target object (`{kind: "ref"|"point"|"css"|"role"|"text", ...}`, the TS `BrowserTarget` shape) or a plain ref string.
    pub fn from_value(v: &Value) -> Res<Target> {
        if let Some(r) = v.as_str() {
            return Ok(Target::Ref(r.to_string()));
        }
        let text = |k: &str| v[k].as_str().map(str::to_string);
        let nth = v["nth"].as_u64().map(|n| n as usize);
        let exact = v["exact"] == json!(true);
        match v["kind"].as_str().unwrap_or("") {
            "ref" => Ok(Target::Ref(text("ref").ok_or("Target ref is missing.")?)),
            "point" => Ok(Target::Point {
                x: v["x"].as_f64().ok_or("Target x is missing.")?,
                y: v["y"].as_f64().ok_or("Target y is missing.")?,
            }),
            "css" => Ok(Target::Css { selector: text("selector").ok_or("Target selector is missing.")?, nth }),
            "role" => Ok(Target::Role { role: text("role").ok_or("Target role is missing.")?, name: text("name"), exact, nth }),
            "text" => Ok(Target::Text { text: text("text").ok_or("Target text is missing.")?, exact, nth }),
            other => err(format!("Unknown target kind: {other}")),
        }
    }

    /// The target of a host call: `params[key]` (object or ref string), else the old flat `ref` / `x`+`y` parameters.
    pub fn from_params(p: &Value, key: &str) -> Res<Option<Target>> {
        if !p[key].is_null() {
            return Self::from_value(&p[key]).map(Some);
        }
        if let Some(r) = p["ref"].as_str().filter(|_| key == "target") {
            return Ok(Some(Target::Ref(r.to_string())));
        }
        if key == "target"
            && let (Some(x), Some(y)) = (p["x"].as_f64(), p["y"].as_f64())
        {
            return Ok(Some(Target::Point { x, y }));
        }
        Ok(None)
    }
}

/// What a target resolved to.
#[derive(Clone, Debug)]
pub struct Resolved {
    /// The element (None for a point).
    pub node: Option<i64>,
    /// Session of the frame process that owns the element (None = the page).
    pub frame: Option<String>,
    pub target_id: Option<String>,
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct ResolveOpts {
    pub deadline: Option<Instant>,
    /// Role targets may name roles that are not actionable (wait conditions).
    pub allow_non_actionable_role: bool,
    /// List the candidates in the ambiguity error (false: only the summary line).
    pub describe_ambiguity: bool,
}

tokio::task_local! {
    /// The deadline of the action being run (TS passes `deadline` down to `#resolveTargetEffect`).
    static ACTION_DEADLINE: Option<Instant>;
    static CHECKED_TARGET: ();
}

pub async fn with_checked_target<F: std::future::Future>(checked: bool, f: F) -> F::Output {
    if checked { CHECKED_TARGET.scope((), f).await } else { f.await }
}

/// Run an action with the TS operation deadline (`Date.now() + timeoutMs`, 10 s by default). Every target lookup,
/// ref re-check and pre-dispatch check inside reads it; without it (`None`) nothing is checked, as in TS.
pub async fn with_deadline<F: std::future::Future>(deadline: Option<Instant>, f: F) -> F::Output {
    ACTION_DEADLINE.scope(deadline, f).await
}

/// The deadline of the running action, if any.
pub fn current_deadline() -> Option<Instant> {
    ACTION_DEADLINE.try_with(|d| *d).ok().flatten()
}

/// TS `assertBeforeDeadline`.
pub fn assert_before(deadline: Option<Instant>) -> Res<()> {
    before(deadline)
}

impl Default for ResolveOpts {
    fn default() -> Self {
        ResolveOpts { deadline: current_deadline(), allow_non_actionable_role: false, describe_ambiguity: true }
    }
}

struct Fingerprint {
    role: String,
    name: String,
    tag: String,
    visible_text: String,
    visible: bool,
}

/// Page part of TS `#targetFingerprint` (byte for byte): null when hidden, detached or without boxes.
const FINGERPRINT_STATE_SCRIPT: &str = r#"function(drawnOnly) {
          if (this.nodeType !== 1 || !this.isConnected || this.getClientRects().length === 0) return null;
          let element = this;
          while (element) {
            if (Element.prototype.hasAttribute.call(element, 'hidden') || Element.prototype.hasAttribute.call(element, 'inert') || (!drawnOnly && String(element.getAttribute('aria-hidden')).toLowerCase() === 'true')) return null;
            const style = getComputedStyle(element);
            if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse' || style.contentVisibility === 'hidden' || (!drawnOnly && style.opacity === '0')) return null;
            const parent = element.parentElement;
            if (parent) element = parent;
            else {
              const root = element.getRootNode();
              element = root?.nodeType === Node.DOCUMENT_FRAGMENT_NODE ? root.host : null;
            }
          }
          return { visibleText: String(this.innerText ?? this.textContent ?? '').replace(/\s+/g, ' ').trim().slice(0, 500) };
        }"#;

/// One element a lookup found, with the frame process it lives in.
#[derive(Clone, Debug)]
pub struct Cand {
    pub node: i64,
    pub session: Option<String>,
    pub child: bool,
    pub target_id: Option<String>,
    pub role: String,
    pub name: String,
}

impl Cand {
    pub fn key(&self) -> String {
        format!("{}:{}", self.target_id.as_deref().unwrap_or("main"), self.node)
    }
    fn resolved(&self) -> Resolved {
        Resolved {
            node: Some(self.node),
            frame: if self.child { self.session.clone() } else { None },
            target_id: self.target_id.clone(),
            x: 0.0,
            y: 0.0,
        }
    }
}

fn nth_missing(target: &Target, matches: usize) -> String {
    format!(
        "{} has no match at that index: it matches {matches} element{}, and nth counts from 0.",
        target.describe(),
        if matches == 1 { "" } else { "s" }
    )
}

fn before(deadline: Option<Instant>) -> Res<()> {
    match deadline {
        Some(d) if Instant::now() >= d => err("Browser wait condition timed out."),
        _ => Ok(()),
    }
}

/// TS `skipGoneFrame`: a frame process that went away while it was read counts as "nothing found".
fn skip_gone<T>(child: bool, r: Res<T>, fallback: T) -> Res<T> {
    match r {
        Err(e) if child && snapshot::is_gone(&e.to_string()) => Ok(fallback),
        other => other,
    }
}

impl Tab {
    /// TS `#resolveTargetEffect`.
    pub async fn resolve_target(&self, target: &Target, o: &ResolveOpts) -> Res<Resolved> {
        let checked = CHECKED_TARGET.try_with(|()| ()).is_ok();
        if !checked {
            let _ = self.note_secrets().await;
        }
        {
            let scrub = self.scrub();
            let names = match target {
                Target::Role { name: Some(n), .. } => scrub.reveals(n),
                Target::Text { text, .. } => scrub.reveals(text),
                Target::Css { selector, .. } => scrub.reveals(selector) || (!checked && scrub.refuses_selector(selector)),
                _ => false,
            };
            if names {
                return err("A target cannot name a filled card value.");
            }
            if scrub.document_secret_shown()
                && matches!(target, Target::Text { .. } | Target::Css { .. } | Target::Role { name: Some(_), .. })
            {
                return err("While the page can show a password or code that CodeBot typed, use a ref from a fresh snapshot as the target until it navigates.");
            }
        }
        match target {
            Target::Point { x, y } => {
                let m = self.cdp().send("Page.getLayoutMetrics", json!({}), Some(self.session())).await?;
                let v = &m["cssLayoutViewport"];
                let (w, h) = (v["clientWidth"].as_f64().unwrap_or(0.0), v["clientHeight"].as_f64().unwrap_or(0.0));
                if *x < 0.0 || *y < 0.0 || *x >= w || *y >= h {
                    return err(format!("Point target is outside the current viewport ({w}x{h})."));
                }
                Ok(Resolved { node: None, frame: None, target_id: None, x: *x, y: *y })
            }
            Target::Ref(r) => {
                let (rec, s) = self.resolve(r)?;
                if let Some(deadline) = o.deadline {
                    self.recheck_ref(&rec, &s, deadline).await?;
                }
                Ok(Resolved {
                    node: Some(rec.backend_node_id),
                    frame: rec.target_id.as_ref().and(s.session),
                    target_id: rec.target_id,
                    x: 0.0,
                    y: 0.0,
                })
            }
            Target::Css { selector, nth } => self.resolve_css(target, selector, *nth, o).await,
            Target::Role { .. } | Target::Text { .. } => self.resolve_semantic(target, o).await,
        }
    }

    /// TS `#resolveTargetEffect` with a deadline: the element must still be drawn and still look like it did in the snapshot.
    async fn recheck_ref(&self, rec: &snapshot::TargetRecord, s: &Sess, deadline: Instant) -> Res<()> {
        before(Some(deadline))?;
        let ctx = if rec.own_frame { actions::node_frame_context(s, rec.backend_node_id).await } else { None };
        let current = if rec.own_frame && ctx.is_none() {
            None
        } else {
            self.target_fingerprint(s, rec.backend_node_id, rec.drawn_only, ctx).await.ok()
        };
        before(Some(deadline))?;
        let Some(current) = current.filter(|c| c.visible) else {
            return err("Element reference is no longer visible.");
        };
        if current.role != rec.role || current.name != rec.name || current.tag != rec.tag || current.visible_text != rec.visible_text {
            return err("Stale browser reference. The target changed after the snapshot.");
        }
        Ok(())
    }

    /// TS `#targetFingerprint`: role, name, tag and visible text of a node now (`visible` false = hidden or detached).
    async fn target_fingerprint(&self, s: &Sess, node: i64, drawn_only: bool, ctx: Option<i64>) -> Res<Fingerprint> {
        let (description, partial, state) = tokio::join!(
            s.call("DOM.describeNode", json!({"backendNodeId": node, "depth": 0})),
            s.call("Accessibility.getPartialAXTree", json!({"backendNodeId": node, "fetchRelatives": false})),
            actions::call_on_node(s, node, FINGERPRINT_STATE_SCRIPT, vec![json!(drawn_only)], ctx),
        );
        let (description, partial, state) = (description?, partial?, state?);
        let dnode = &description["node"];
        let ax_nodes: Vec<&Value> = partial["nodes"].as_array().map(|a| a.iter().filter(|n| n.is_object()).collect()).unwrap_or_default();
        let ax = ax_nodes.iter().find(|n| n["backendDOMNodeId"].as_i64() == Some(node)).or(ax_nodes.first()).copied();
        let visible_text = state["visibleText"].as_str().unwrap_or("").to_string();
        let (role, name) = if drawn_only {
            snapshot::control_identity(dnode, ax, &visible_text)
        } else {
            match ax {
                Some(ax) => {
                    let r = snapshot::ax_value(&ax["role"]).to_lowercase();
                    (if r.is_empty() { snapshot::fallback_role(dnode) } else { r }, slice16(&snapshot::ax_value(&ax["name"]), 500))
                }
                None => (snapshot::fallback_role(dnode), String::new()),
            }
        };
        let tag = ["localName", "nodeName"].iter().map(|k| dnode[*k].as_str().unwrap_or("")).find(|v| !v.is_empty()).unwrap_or("").to_lowercase();
        Ok(Fingerprint { role, name, tag, visible_text, visible: state.is_object() })
    }

    async fn release_objects(&self, items: &[(String, Capture)]) {
        for (id, cap) in items {
            let _ = self
                .cdp()
                .send("Runtime.releaseObject", json!({"objectId": id}), cap.session.as_deref())
                .await;
        }
    }

    async fn described_match(&self, object_id: &str, cap: &Capture, name: &str) -> Res<Option<Cand>> {
        let d = self
            .cdp()
            .send("DOM.describeNode", json!({"objectId": object_id, "depth": 0}), cap.session.as_deref())
            .await?;
        let node = &d["node"];
        let id = node["backendNodeId"].as_i64().unwrap_or(0);
        if id == 0 {
            return Ok(None);
        }
        Ok(Some(Cand {
            node: id,
            session: cap.session.clone(),
            child: cap.child,
            target_id: cap.target_id.clone(),
            role: snapshot::fallback_role(node),
            name: name.to_string(),
        }))
    }

    async fn resolve_css(&self, target: &Target, selector: &str, nth: Option<usize>, o: &ResolveOpts) -> Res<Resolved> {
        let limit = nth.map_or(MAX_TARGET_CANDIDATES, |n| n + 1);
        let mut matches: Vec<(String, Capture)> = vec![];
        for cap in self.captures(usize::MAX, None) {
            let found = skip_gone(
                cap.child,
                snapshot::css_matches(self.cdp(), cap.session.as_deref(), selector, limit).await,
                vec![],
            );
            match found {
                Ok(ids) => matches.extend(ids.into_iter().map(|id| (id, cap.clone()))),
                Err(e) => {
                    self.release_objects(&matches).await;
                    return Err(e);
                }
            }
            if matches.len() >= limit {
                break;
            }
        }
        if let Some(n) = nth {
            let chosen = (n < matches.len()).then(|| matches.remove(n));
            let others = std::mem::take(&mut matches);
            self.release_objects(&others).await;
            if let Some(c) = chosen {
                matches.push(c);
            } else if !others.is_empty() {
                return err(nth_missing(target, others.len()));
            }
        }
        if matches.len() > 1 {
            let summary = format!(
                "CSS selector is ambiguous (at least {} matches): {selector}",
                matches.len().min(MAX_TARGET_CANDIDATES)
            );
            if !o.describe_ambiguity {
                self.release_objects(&matches).await;
                return err(summary);
            }
            let mut kept: Vec<(Cand, usize)> = vec![];
            for (i, (id, cap)) in matches.iter().take(MAX_TARGET_CANDIDATES).enumerate() {
                if let Ok(Some(c)) = self.described_match(id, cap, "").await {
                    kept.push((c, i));
                }
            }
            self.release_objects(&matches).await;
            let cands: Vec<Cand> = kept.iter().map(|k| k.0.clone()).collect();
            let positions: Vec<usize> = kept.iter().map(|k| k.1).collect();
            return self.ambiguous(&summary, &cands, Some(&positions), o.deadline).await;
        }
        let Some((id, cap)) = matches.pop() else {
            return err(format!("No element matches CSS selector: {selector}"));
        };
        let resolved = self.described_match(&id, &cap, "").await;
        self.release_objects(&[(id, cap)]).await;
        match resolved? {
            Some(c) => Ok(c.resolved()),
            None => err(format!("Unable to resolve CSS selector: {selector}")),
        }
    }

    /// Role / text lookup over the page and every frame process: AX tree first, then (text) visible text.
    pub async fn semantic_candidates(&self, target: &Target, o: &ResolveOpts, limit: usize) -> Res<Vec<Cand>> {
        let (role_name, text_target) = match target {
            Target::Role { role, name, exact, .. } => (Some((role.as_str(), name.as_deref(), *exact)), None),
            Target::Text { text, exact, .. } => (None, Some((text.as_str(), *exact))),
            _ => return err("A role or text target is required."),
        };
        let generation = self.nav_generation();
        let mut cands: Vec<Cand> = vec![];
        let mut seen: HashSet<String> = HashSet::new();
        'caps: for cap in self.captures(usize::MAX, None) {
            before(o.deadline)?;
            let st = match (role_name, text_target) {
                (Some((role, name, exact)), _) => SemanticTarget::Role { role, name, exact },
                (_, Some((text, exact))) => SemanticTarget::Text { text, exact },
                _ => unreachable!(),
            };
            let found = skip_gone(
                cap.child,
                snapshot::semantic_ax_matches(self.cdp(), cap.session.as_deref(), &st, o.allow_non_actionable_role, limit).await,
                vec![],
            )?;
            for m in found {
                let c = Cand {
                    node: m.backend_node_id,
                    session: cap.session.clone(),
                    child: cap.child,
                    target_id: cap.target_id.clone(),
                    role: m.role,
                    name: m.name,
                };
                if !seen.insert(c.key()) {
                    continue;
                }
                cands.push(c);
                if cands.len() >= limit {
                    break;
                }
            }
            if cands.len() >= limit {
                break 'caps;
            }
            if let Some((text, exact)) = text_target {
                before(o.deadline)?;
                let ids = skip_gone(
                    cap.child,
                    snapshot::visible_text_object_matches(self.cdp(), cap.session.as_deref(), text, exact, limit).await,
                    vec![],
                )?;
                let mut outcome: Res<()> = Ok(());
                for id in &ids {
                    match skip_gone(cap.child, self.described_match(id, &cap, text).await, None) {
                        Ok(Some(c)) => {
                            if !seen.insert(c.key()) {
                                continue;
                            }
                            cands.push(c);
                            if cands.len() >= limit {
                                break;
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            outcome = Err(e);
                            break;
                        }
                    }
                }
                snapshot::release_all(self.cdp(), cap.session.as_deref(), &ids).await;
                outcome?;
            }
            if cands.len() >= limit {
                break 'caps;
            }
        }
        if generation != self.nav_generation() {
            return err("Page navigated during semantic target collection. Take a fresh snapshot.");
        }
        Ok(cands)
    }

    async fn resolve_semantic(&self, target: &Target, o: &ResolveOpts) -> Res<Resolved> {
        let nth = match target {
            Target::Role { nth, .. } | Target::Text { nth, .. } => *nth,
            _ => None,
        };
        let limit = nth.map_or(MAX_TARGET_CANDIDATES, |n| n + 1);
        let mut cands = self.semantic_candidates(target, o, limit).await?;
        if let Some(n) = nth {
            let Some(chosen) = cands.get(n).cloned() else {
                return err(if cands.is_empty() {
                    format!("No element matches {}.", target.describe())
                } else {
                    nth_missing(target, cands.len())
                });
            };
            cands = vec![chosen];
        }
        let Some(found) = cands.first() else {
            return err(format!("No element matches {}.", target.describe()));
        };
        if cands.len() > 1 {
            let summary = format!("Target is ambiguous (at least {} matches): {}", cands.len(), target.describe());
            if !o.describe_ambiguity {
                return err(summary);
            }
            return self.ambiguous(&summary, &cands, None, o.deadline).await;
        }
        Ok(found.resolved())
    }

    /// TS `#ambiguousTarget`: always an error, listing the candidates with their refs.
    async fn ambiguous(&self, summary: &str, cands: &[Cand], positions: Option<&[usize]>, deadline: Option<Instant>) -> Res<Resolved> {
        let mut texts: std::collections::HashMap<String, TargetCandidateText> = Default::default();
        let mut sessions: Vec<Option<String>> = vec![];
        for c in cands {
            if !sessions.contains(&c.session) {
                sessions.push(c.session.clone());
            }
        }
        for session in sessions {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                break;
            }
            let own: Vec<&Cand> = cands.iter().filter(|c| c.session == session).collect();
            let ids: Vec<i64> = own.iter().map(|c| c.node).collect();
            let described = snapshot::describe_target_candidates(self.cdp(), session.as_deref(), &ids).await.unwrap_or_default();
            for (c, d) in own.iter().zip(described) {
                if let Some(d) = d {
                    texts.insert(c.key(), d);
                }
            }
        }
        let labels: Vec<String> = cands
            .iter()
            .map(|c| {
                let name = slice16(&c.name, 120);
                if name.is_empty() { texts.get(&c.key()).map(|t| t.text.clone()).unwrap_or_default() } else { name }
            })
            .collect();
        let revision = self.last_revision();
        let mut missing_ref = false;
        let json_str = |s: &str| serde_json::to_string(s).unwrap_or_default();
        let lines: Vec<String> = cands
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let text = texts.get(&c.key());
                let label = &labels[i];
                let mut tokens = vec![format!("{}.", positions.and_then(|p| p.get(i)).copied().unwrap_or(i) + 1)];
                let r = format!("{revision}:{}", c.key());
                if revision != 0 && self.has_ref(&r) {
                    tokens.push(format!("ref={r}"));
                } else {
                    missing_ref = true;
                }
                if !c.role.is_empty() {
                    tokens.push(c.role.clone());
                } else if let Some(t) = text.filter(|t| !t.tag.is_empty()) {
                    tokens.push(format!("<{}>", t.tag));
                }
                tokens.push(json_str(label));
                let shared = label.is_empty() || labels.iter().filter(|o| *o == label).count() > 1;
                if let Some(t) = text.filter(|t| shared && !t.item.is_empty() && t.item != *label) {
                    tokens.push(format!("in {}", json_str(&t.item)));
                }
                tokens.join(" ")
            })
            .collect();
        let message = [
            vec![format!("{summary}. No input was sent. Candidates:")],
            lines,
            vec![format!(
                "Act on the ref of the intended item, add nth (0 for candidate 1) to the target, or use a target that matches only that item.{} If the task does not say which item, ask the user.",
                if missing_ref { " Take a fresh snapshot to get a ref for a candidate that has none." } else { "" }
            )],
        ]
        .concat()
        .join("\n");
        err(self.scrub().text(&message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_like_ts() {
        assert_eq!(Target::Css { selector: "a.b".into(), nth: Some(2) }.describe(), "css a.b nth=2");
        assert_eq!(
            Target::Role { role: "button".into(), name: Some("Go".into()), exact: false, nth: None }.describe(),
            "role button \u{201c}Go\u{201d}"
        );
        assert_eq!(Target::Role { role: "button".into(), name: Some(String::new()), exact: false, nth: None }.describe(), "role button");
        assert_eq!(Target::Text { text: "Hi".into(), exact: true, nth: Some(0) }.describe(), "text \u{201c}Hi\u{201d} nth=0");
        assert_eq!(Target::Point { x: 3.0, y: 4.5 }.describe(), "point 3,4.5");
        assert_eq!(Target::Ref("4:main:12".into()).describe(), "ref 4:main:12@4");
    }

    #[test]
    fn parses_objects_and_flat_params() {
        let t = Target::from_value(&json!({"kind": "role", "role": "link", "name": "x", "exact": true, "nth": 1})).unwrap();
        assert_eq!(t, Target::Role { role: "link".into(), name: Some("x".into()), exact: true, nth: Some(1) });
        assert_eq!(Target::from_params(&json!({"ref": "1:main:2"}), "target").unwrap(), Some(Target::Ref("1:main:2".into())));
        assert_eq!(Target::from_params(&json!({"x": 1, "y": 2}), "target").unwrap(), Some(Target::Point { x: 1.0, y: 2.0 }));
        assert_eq!(Target::from_params(&json!({}), "target").unwrap(), None);
        assert!(Target::from_value(&json!({"kind": "weird"})).is_err());
    }
}
