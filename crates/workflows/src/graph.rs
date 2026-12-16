//! Workflow graph walk from `workflow-walk.ts` and `workflowLoopEdges` (`ipc-workflows.ts`): loop edges, run scope,
//! which steps run or skip next, step inputs, and the prompt texts. Pure: the step store is a plain list of `Step`s
//! (the SQL `workflow-run-store.ts` stays behind a trait later). JS `Set`/`Map` iteration order is insertion order and
//! the results depend on it, so ordered sets are used. Secret redaction (`redactText`) is passed in as a function.
use crate::nodes;
use crate::schedule::is_js_space;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub const WORKFLOW_STEP_INPUT_LIMIT: usize = 32_000; // INPUT_LIMITS.workflowStepInput (UTF-16 units)
const MISSING_ERROR_LIMIT: usize = 300;
const AGENT_INPUT_BLOCK: &str = "\n\n--- input ---\n";
const GROK_VIDEO_REFERENCE_LIMIT: usize = 14;
const VIDEO_VOICES: [&str; 4] = ["ara", "eve", "leo", "rex"];
const DEFAULT_PROVIDER_ACCOUNT_ID: &str = "default";

#[derive(Debug, Clone, Default)]
pub struct OSet {
    list: Vec<String>,
    seen: HashSet<String>,
}
impl OSet {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn from_items<I: IntoIterator<Item = String>>(items: I) -> Self {
        let mut s = Self::new();
        for i in items {
            s.insert(i);
        }
        s
    }
    pub fn insert(&mut self, id: String) -> bool {
        if self.seen.contains(&id) {
            return false;
        }
        self.seen.insert(id.clone());
        self.list.push(id);
        true
    }
    pub fn contains(&self, id: &str) -> bool {
        self.seen.contains(id)
    }
    pub fn iter(&self) -> impl Iterator<Item = &String> {
        self.list.iter()
    }
    pub fn to_vec(&self) -> Vec<String> {
        self.list.clone()
    }
    pub fn len(&self) -> usize {
        self.list.len()
    }
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct Node {
    pub id: String,
    pub kind: String,
    pub fields: Map<String, Value>,
    pub at: Option<(f64, f64)>,
}
#[derive(Debug, Clone)]
pub struct Edge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub ty: String,
    /// `None`: key absent (JS `undefined`); `Some(Null)` is JSON null.
    pub branch: Option<Value>,
}
#[derive(Debug, Clone, Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}
#[derive(Debug, Clone)]
pub struct Step {
    pub id: String,
    pub node_id: String,
    pub kind: String,
    pub status: String,
    pub branch: Option<Value>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub sequence: i64,
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_owned()
}

impl Graph {
    pub fn from_value(v: &Value) -> Graph {
        let nodes = v["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|n| Node {
                id: text(n, "id"),
                kind: text(n, "kind"),
                fields: n.get("fields").and_then(Value::as_object).cloned().unwrap_or_default(),
                at: n
                    .get("at")
                    .filter(|a| a.is_object())
                    .map(|a| (a["x"].as_f64().unwrap_or(0.0), a["y"].as_f64().unwrap_or(0.0))),
            })
            .collect();
        let edges = v["edges"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| Edge {
                id: text(e, "id"),
                from: text(e, "from"),
                to: text(e, "to"),
                ty: text(e, "type"),
                branch: e.get("branch").cloned(),
            })
            .collect();
        Graph { nodes, edges }
    }
}
impl Step {
    pub fn from_value(v: &Value) -> Step {
        Step {
            id: text(v, "id"),
            node_id: text(v, "nodeId"),
            kind: text(v, "kind"),
            status: text(v, "status"),
            branch: v.get("branch").cloned(),
            output: v.get("output").and_then(Value::as_str).map(str::to_owned),
            error: v.get("error").and_then(Value::as_str).map(str::to_owned),
            sequence: v["sequence"].as_i64().unwrap_or(0),
        }
    }
}

pub fn is_step_kind(kind: &str) -> bool {
    !matches!(kind, "text" | "note" | "shape")
}
pub fn is_open_step(step: &Step) -> bool {
    matches!(step.status.as_str(), "running" | "approval")
}

type EdgeMap<'a> = HashMap<&'a str, Vec<&'a Edge>>;
fn edges_by<'a>(edges: impl IntoIterator<Item = &'a Edge>, to: bool) -> EdgeMap<'a> {
    let mut map: EdgeMap = HashMap::new();
    for e in edges {
        map.entry(if to { e.to.as_str() } else { e.from.as_str() }).or_default().push(e);
    }
    map
}

// ------------------------------------------------------------------------------------------ workflowLoopEdges

fn walk_order(nodes: &[Node], edges: &[Edge]) -> (HashMap<String, usize>, bool) {
    let next = edges_by(edges, false);
    let entered: HashSet<&str> = edges.iter().map(|e| e.to.as_str()).collect();
    let starts = nodes
        .iter()
        .filter(|n| !entered.contains(n.id.as_str()))
        .chain(nodes.iter().filter(|n| entered.contains(n.id.as_str())));
    let mut order: HashMap<String, usize> = HashMap::new();
    let mut open: HashSet<String> = HashSet::new();
    let mut cyclic = false;
    for start in starts {
        if order.contains_key(&start.id) {
            continue;
        }
        order.insert(start.id.clone(), order.len());
        open.insert(start.id.clone());
        let mut stack: Vec<(String, usize)> = vec![(start.id.clone(), 0)];
        while let Some(top) = stack.last_mut() {
            let edge = next.get(top.0.as_str()).and_then(|l| l.get(top.1)).copied();
            let Some(edge) = edge else {
                let id = top.0.clone();
                stack.pop();
                open.remove(&id);
                continue;
            };
            top.1 += 1;
            if open.contains(&edge.to) {
                cyclic = true;
            } else if !order.contains_key(&edge.to) {
                order.insert(edge.to.clone(), order.len());
                open.insert(edge.to.clone());
                stack.push((edge.to.clone(), 0));
            }
        }
    }
    (order, cyclic)
}

fn reached_by(origin: &str, edges: &EdgeMap, to_end: bool) -> OSet {
    let mut seen = OSet::from_items([origin.to_owned()]);
    let mut pending = vec![origin.to_owned()];
    while let Some(id) = pending.pop() {
        for e in edges.get(id.as_str()).into_iter().flatten() {
            let end = if to_end { &e.to } else { &e.from };
            if seen.insert(end.clone()) {
                pending.push(end.clone());
            }
        }
    }
    seen
}

fn loop_groups(group: &OSet, inside: &[&Edge]) -> Vec<OSet> {
    let next = edges_by(inside.iter().copied(), false);
    let back = edges_by(inside.iter().copied(), true);
    let mut placed: HashSet<String> = HashSet::new();
    let mut loops = Vec::new();
    for id in group.iter() {
        if placed.contains(id) {
            continue;
        }
        let behind = reached_by(id, &back, false);
        let lp = OSet::from_items(reached_by(id, &next, true).iter().filter(|e| behind.contains(e)).cloned());
        for e in lp.iter() {
            placed.insert(e.clone());
        }
        if lp.len() > 1 {
            loops.push(lp);
        }
    }
    loops
}

fn top_left(ids: &[String], place: &HashMap<&str, Option<(f64, f64)>>) -> Vec<String> {
    let placed: Vec<&String> = ids.iter().filter(|id| place.get(id.as_str()).copied().flatten().is_some()).collect();
    if placed.len() < ids.len() {
        return ids.to_vec();
    }
    let at = |id: &String| place[id.as_str()].unwrap_or((0.0, 0.0));
    let x = placed.iter().map(|id| at(id).0).fold(f64::INFINITY, f64::min);
    let left: Vec<&&String> = placed.iter().filter(|id| at(id).0 == x).collect();
    let y = left.iter().map(|id| at(id).1).fold(f64::INFINITY, f64::min);
    left.into_iter().filter(|id| at(id).1 == y).map(|id| (**id).clone()).collect()
}

/// `workflowLoopEdges`: the ids of the edges that close a loop (the walk treats them as back edges).
pub fn workflow_loop_edges(nodes: &[Node], edges: &[Edge]) -> OSet {
    let (order, cyclic) = walk_order(nodes, edges);
    let mut loops = OSet::from_items(edges.iter().filter(|e| e.from == e.to).map(|e| e.id.clone()));
    if !cyclic {
        return loops;
    }
    let place: HashMap<&str, Option<(f64, f64)>> = nodes.iter().map(|n| (n.id.as_str(), n.at)).collect();
    let into = edges_by(edges, true);
    let rank = |id: &str| order.get(id).map_or(f64::INFINITY, |o| *o as f64);
    let first_reached = |ids: &[String]| -> String {
        let mut best = ids[0].clone();
        for id in &ids[1..] {
            if rank(id) < rank(&best) {
                best = id.clone();
            }
        }
        best
    };
    let mut pending = vec![OSet::from_items(nodes.iter().map(|n| n.id.clone()))];
    while let Some(group) = pending.pop() {
        let inside: Vec<&Edge> = edges
            .iter()
            .filter(|e| group.contains(&e.from) && group.contains(&e.to) && !loops.contains(&e.id))
            .collect();
        for lp in loop_groups(&group, &inside) {
            let entries: Vec<String> = lp
                .iter()
                .filter(|id| into.get(id.as_str()).into_iter().flatten().any(|e| !lp.contains(&e.from)))
                .cloned()
                .collect();
            let start =
                if entries.is_empty() { first_reached(&lp.to_vec()) } else { first_reached(&top_left(&entries, &place)) };
            for e in &inside {
                if e.to == start && lp.contains(&e.from) {
                    loops.insert(e.id.clone());
                }
            }
            pending.push(lp);
        }
    }
    loops
}

// ------------------------------------------------------------------------------------------------ the walk

fn reach(origin: &str, next: &EdgeMap) -> OSet {
    reached_by(origin, next, true)
}

fn graph_order(nodes: &[Node], forward: &[&Edge], scope: &OSet) -> Vec<String> {
    let edges: Vec<&Edge> =
        forward.iter().copied().filter(|e| scope.contains(&e.from) && scope.contains(&e.to)).collect();
    let mut remaining: HashMap<String, i64> = scope.iter().map(|id| (id.clone(), 0)).collect();
    for e in &edges {
        *remaining.entry(e.to.clone()).or_insert(0) += 1;
    }
    let next = edges_by(edges.iter().copied(), false);
    let mut ready: std::collections::VecDeque<String> =
        nodes.iter().filter(|n| remaining.get(&n.id) == Some(&0)).map(|n| n.id.clone()).collect();
    let mut order = Vec::new();
    while let Some(id) = ready.pop_front() {
        order.push(id.clone());
        for e in next.get(id.as_str()).into_iter().flatten() {
            let left = remaining.get(&e.to).copied().unwrap_or(1) - 1;
            remaining.insert(e.to.clone(), left);
            if left == 0 {
                ready.push_back(e.to.clone());
            }
        }
    }
    order
}

fn forward_edges<'a>(graph: &'a Graph, loops: &OSet) -> Vec<&'a Edge> {
    graph.edges.iter().filter(|e| !loops.contains(&e.id)).collect()
}

pub struct RunStart {
    pub trigger_node_id: Option<String>,
    pub from_node_id: Option<String>,
}

/// `runScope`: `(nodes, reused)`, both in the TS iteration order.
pub fn run_scope(graph: &Graph, start: &RunStart, answered: &HashSet<String>) -> (Vec<String>, Vec<String>) {
    let steps: Vec<&Node> = graph.nodes.iter().filter(|n| is_step_kind(&n.kind)).collect();
    let step_by: HashMap<&str, &Node> = steps.iter().map(|n| (n.id.as_str(), *n)).collect();
    let origin = start.trigger_node_id.as_ref().or(start.from_node_id.as_ref());
    let Some(origin) = origin.filter(|o| step_by.contains_key(o.as_str())) else {
        return (steps.iter().map(|n| n.id.clone()).collect(), vec![]);
    };
    let loops = workflow_loop_edges(&graph.nodes, &graph.edges);
    let forward = forward_edges(graph, &loops);
    let ahead = reach(origin, &edges_by(forward.iter().copied(), false));
    let after = reach(origin, &edges_by(&graph.edges, false));
    let before = edges_by(&graph.edges, true);
    let mut nodes = after.clone();
    let mut reused = OSet::new();
    if start.from_node_id.is_some() {
        for id in after.iter() {
            if !ahead.contains(id) && answered.contains(id) {
                reused.insert(id.clone());
            }
        }
    }
    let mut pending: Vec<String> = after.iter().filter(|id| !reused.contains(id)).cloned().collect();
    while let Some(id) = pending.pop() {
        for edge in before.get(id.as_str()).into_iter().flatten() {
            let Some(source) = step_by.get(edge.from.as_str()) else { continue };
            if nodes.contains(&source.id) {
                continue;
            }
            if start.trigger_node_id.is_some() && source.kind == "trigger" {
                continue;
            }
            nodes.insert(source.id.clone());
            if start.from_node_id.is_some() && answered.contains(&source.id) {
                reused.insert(source.id.clone());
                continue;
            }
            pending.push(source.id.clone());
        }
    }
    let ordered = graph_order(&graph.nodes, &forward, &reused);
    (nodes.to_vec(), ordered)
}

fn runtime_fields_of(node: &Node) -> Map<String, Value> {
    let mut out = Map::new();
    for name in nodes::runtime_fields(&node.kind) {
        match node.fields.get(name) {
            None => {}
            Some(Value::String(s)) if s.is_empty() => {}
            Some(v) => {
                out.insert(name.to_owned(), v.clone());
            }
        }
    }
    out
}

fn reads_of(node: &Node, graph: &Graph) -> Value {
    let inputs: Vec<Value> = graph
        .edges
        .iter()
        .filter(|e| e.to == node.id)
        .map(|e| json!([e.from, e.ty, e.branch.clone().unwrap_or(Value::Null)]))
        .collect();
    json!([Value::Object(runtime_fields_of(node)), inputs])
}

fn node_changed(id: &str, earlier: &Graph, current: &Graph) -> bool {
    let before = earlier.nodes.iter().find(|n| n.id == id);
    let now = current.nodes.iter().find(|n| n.id == id);
    let (Some(before), Some(now)) = (before, now) else { return true };
    if before.kind != now.kind {
        return true;
    }
    now.kind != "trigger" && reads_of(before, earlier) != reads_of(now, current)
}

/// `currentAnswers`: the node ids whose answers are still valid, in the order of `answered`.
pub fn current_answers(graph: &Graph, answered: &[Step], ran_with: &dyn Fn(&Step) -> Option<Graph>) -> Vec<String> {
    let changed: Vec<String> = answered
        .iter()
        .filter(|s| ran_with(s).is_some_and(|earlier| node_changed(&s.node_id, &earlier, graph)))
        .map(|s| s.node_id.clone())
        .collect();
    let loops = workflow_loop_edges(&graph.nodes, &graph.edges);
    let next = edges_by(forward_edges(graph, &loops), false);
    let mut stale = OSet::new();
    for id in &changed {
        for r in reach(id, &next).iter() {
            stale.insert(r.clone());
        }
    }
    answered.iter().filter(|s| !stale.contains(&s.node_id)).map(|s| s.node_id.clone()).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub enum WalkAction {
    Run { node_id: String, inputs: Vec<String> },
    Skip { node_id: String },
}
impl WalkAction {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Run { node_id, inputs } => json!({"nodeId": node_id, "action": "run", "inputs": inputs}),
            Self::Skip { node_id } => json!({"nodeId": node_id, "action": "skip"}),
        }
    }
}

fn edge_active(edge: &Edge, source: &Step) -> bool {
    source.status == "done" && (source.kind != "condition" || edge.branch == source.branch)
}

struct Reasons<'a> {
    before: &'a EdgeMap<'a>,
    loops: &'a OSet,
    latest: &'a HashMap<String, Step>,
    redact: &'a dyn Fn(&str) -> String,
}

fn is_join(kind: Option<&str>, edges: &[&Edge], loops: &OSet) -> bool {
    matches!(kind, Some("llm" | "agent")) && edges.iter().filter(|e| !loops.contains(&e.id)).count() > 1
}

fn text_edges<'a>(kinds: &HashMap<&str, &str>, edges: &[&'a Edge]) -> Vec<&'a Edge> {
    edges.iter().copied().filter(|e| !matches!(kinds.get(e.from.as_str()), Some(&"image" | &"asset"))).collect()
}

fn edge_inputs(join: bool, edges: &[&Edge], reasons: &Reasons) -> Vec<String> {
    let mut out = Vec::new();
    for edge in edges {
        let Some(source) = reasons.latest.get(&edge.from) else { continue };
        if edge_active(edge, source) {
            out.push(source.output.clone().unwrap_or_default());
            continue;
        }
        if !join || reasons.loops.contains(&edge.id) {
            continue;
        }
        if let Some(reason) = missing_answer(source, reasons, &mut HashSet::new()) {
            out.push(reason);
        }
    }
    out
}

fn with_error(text: &str, error: Option<&str>, redact: &dyn Fn(&str) -> String) -> String {
    let trimmed = error.map_or("", js_trim);
    let clean = redact(trimmed);
    if clean.is_empty() {
        return text.to_owned();
    }
    let chars: Vec<char> = clean.chars().collect();
    let quoted = if chars.len() > MISSING_ERROR_LIMIT {
        format!("{}…", chars[..MISSING_ERROR_LIMIT].iter().collect::<String>())
    } else {
        clean
    };
    format!("{text} Error: {quoted}")
}

fn missing_answer(source: &Step, reasons: &Reasons, seen: &mut HashSet<String>) -> Option<String> {
    if source.status == "failed" {
        return Some(with_error("No answer: this step failed.", source.error.as_deref(), reasons.redact));
    }
    if source.status == "stopped" {
        return Some(with_error("No answer: this step was stopped.", source.error.as_deref(), reasons.redact));
    }
    if source.status != "skipped" || seen.contains(&source.node_id) {
        return None;
    }
    seen.insert(source.node_id.clone());
    for edge in reasons.before.get(source.node_id.as_str()).into_iter().flatten() {
        let Some(earlier) = reasons.latest.get(&edge.from) else { continue };
        if reasons.loops.contains(&edge.id) || earlier.status == "done" {
            continue;
        }
        if let Some(reason) = missing_answer(earlier, reasons, seen) {
            return Some(reason.replacen("No answer: this step", "No answer: a step before this one", 1));
        }
    }
    None
}

/// `endedWithoutAnswer`.
pub fn ended_without_answer(
    graph: &Graph,
    node_id: &str,
    latest: &HashMap<String, Step>,
    redact: &dyn Fn(&str) -> String,
) -> bool {
    let Some(source) = latest.get(node_id) else { return false };
    let before = edges_by(&graph.edges, true);
    let loops = workflow_loop_edges(&graph.nodes, &graph.edges);
    missing_answer(source, &Reasons { before: &before, loops: &loops, latest, redact }, &mut HashSet::new()).is_some()
}

/// `nextActions`.
pub fn next_actions(
    graph: &Graph,
    scope: &OSet,
    latest: &HashMap<String, Step>,
    redact: &dyn Fn(&str) -> String,
) -> Vec<WalkAction> {
    let loops = workflow_loop_edges(&graph.nodes, &graph.edges);
    let forward = forward_edges(graph, &loops);
    let before = edges_by(&graph.edges, true);
    let kinds: HashMap<&str, &str> = graph.nodes.iter().map(|n| (n.id.as_str(), n.kind.as_str())).collect();
    let reasons = Reasons { before: &before, loops: &loops, latest, redact };
    let mut due = HashSet::new();
    let mut this_round = HashSet::new();
    let mut actions = Vec::new();
    for node_id in graph_order(&graph.nodes, &forward, scope) {
        let current = latest.get(&node_id);
        if current.is_some_and(is_open_step) {
            continue;
        }
        let all_in: &[&Edge] = before.get(node_id.as_str()).map_or(&[], |v| v.as_slice());
        let edges: Vec<&Edge> = all_in.iter().copied().filter(|e| scope.contains(&e.from)).collect();
        let ahead: Vec<&Edge> = edges.iter().copied().filter(|e| !loops.contains(&e.id)).collect();
        let back: Vec<&Edge> = edges.iter().copied().filter(|e| loops.contains(&e.id)).collect();
        let newer = |edge: &Edge| {
            latest.get(&edge.from).is_some_and(|source| current.is_none_or(|c| source.sequence > c.sequence))
        };
        let next_pass = back.iter().any(|e| latest.get(&e.from).is_some_and(|s| edge_active(e, s)) && newer(e));
        let input_changes = ahead.iter().any(|e| newer(e) || this_round.contains(&e.from));
        if current.is_some() && !next_pass && !input_changes {
            continue;
        }
        due.insert(node_id.clone());
        if current.is_none() || input_changes {
            this_round.insert(node_id.clone());
        }
        if ahead.iter().any(|e| due.contains(&e.from) || latest.get(&e.from).is_none_or(is_open_step)) {
            continue;
        }
        let outside = all_in.len() > edges.len();
        let answered = edges.iter().any(|e| latest.get(&e.from).is_some_and(|s| edge_active(e, s)));
        if !answered && (!ahead.is_empty() || outside) {
            actions.push(WalkAction::Skip { node_id });
            continue;
        }
        let join = is_join(kinds.get(node_id.as_str()).copied(), all_in, &loops);
        let inputs = edge_inputs(join, &text_edges(&kinds, &edges), &reasons);
        actions.push(WalkAction::Run { node_id, inputs });
    }
    actions
}

/// `soloInputs`.
pub fn solo_inputs(
    graph: &Graph,
    node_id: &str,
    answered: &HashMap<String, Step>,
    redact: &dyn Fn(&str) -> String,
) -> Vec<String> {
    let kinds: HashMap<&str, &str> = graph.nodes.iter().map(|n| (n.id.as_str(), n.kind.as_str())).collect();
    let loops = workflow_loop_edges(&graph.nodes, &graph.edges);
    let before = edges_by(&graph.edges, true);
    let edges: &[&Edge] = before.get(node_id).map_or(&[], |v| v.as_slice());
    let reasons = Reasons { before: &before, loops: &loops, latest: answered, redact };
    edge_inputs(is_join(kinds.get(node_id).copied(), edges, &loops), &text_edges(&kinds, edges), &reasons)
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaInput {
    pub from: String,
    pub attachment_id: String,
    pub file: bool,
}
impl MediaInput {
    pub fn to_json(&self) -> Value {
        if self.file {
            json!({"from": self.from, "attachmentId": self.attachment_id, "file": true})
        } else {
            json!({"from": self.from, "attachmentId": self.attachment_id})
        }
    }
}

fn field_text(node: &Node, name: &str) -> String {
    node.fields.get(name).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn edge_file(node: Option<&Node>, latest: &HashMap<String, Step>) -> Vec<MediaInput> {
    let Some(node) = node else { return vec![] };
    if node.kind == "asset" {
        let id = field_text(node, "fileId");
        return if id.is_empty() {
            vec![]
        } else {
            vec![MediaInput { from: node.id.clone(), attachment_id: id, file: false }]
        };
    }
    if node.kind != "image" {
        return vec![];
    }
    match latest.get(&node.id) {
        Some(s) if s.status == "done" && s.output.as_deref().is_some_and(|o| !o.is_empty()) => {
            vec![MediaInput { from: node.id.clone(), attachment_id: s.output.clone().unwrap_or_default(), file: false }]
        }
        _ => vec![],
    }
}

/// `mediaInputs`.
pub fn media_inputs(graph: &Graph, node_id: &str, latest: &HashMap<String, Step>) -> Vec<MediaInput> {
    let nodes: HashMap<&str, &Node> = graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut out = Vec::new();
    for edge in &graph.edges {
        if edge.to != node_id || (edge.ty != "image" && edge.ty != "file") {
            continue;
        }
        for mut input in edge_file(nodes.get(edge.from.as_str()).copied(), latest) {
            if edge.ty == "file" {
                input.file = true;
            }
            out.push(input);
        }
    }
    out
}

/// `agentFileInputs`.
pub fn agent_file_inputs(graph: &Graph, node_id: &str, latest: &HashMap<String, Step>) -> Vec<String> {
    let nodes: HashMap<&str, &Node> = graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut out = OSet::new();
    for edge in graph.edges.iter().filter(|e| e.to == node_id) {
        for f in edge_file(nodes.get(edge.from.as_str()).copied(), latest) {
            out.insert(f.attachment_id);
        }
    }
    out.to_vec()
}

/// `stepRecord`: `{settings, sources}`.
pub fn step_record(graph: &Graph, node: &Node, latest: &HashMap<String, Step>) -> Value {
    let nodes: HashMap<&str, &Node> = graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut sources = Vec::new();
    for edge in graph.edges.iter().filter(|e| e.to == node.id) {
        let source = latest.get(&edge.from);
        let step_id = source.filter(|s| edge_active(edge, s)).map(|s| s.id.clone());
        let attachment =
            edge_file(nodes.get(edge.from.as_str()).copied(), latest).into_iter().next().map(|f| f.attachment_id);
        if step_id.is_none() && attachment.is_none() {
            continue;
        }
        sources.push(json!({"from": edge.from, "type": edge.ty, "stepId": step_id, "attachmentId": attachment}));
    }
    json!({"settings": Value::Object(runtime_fields_of(node)), "sources": sources})
}

pub fn unsupported_node(node: &Node) -> bool {
    match node.kind.as_str() {
        "asset" => field_text(node, "fileId").is_empty(),
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------- prompt texts

/// JS `String.prototype.trim`.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `inputText`. A cut inside a surrogate pair cannot be written as a Rust string: the lone half is dropped.
pub fn input_text(inputs: &[String]) -> String {
    let parts: Vec<&str> = inputs.iter().map(|i| js_trim(i)).filter(|i| !i.is_empty()).collect();
    let text = if parts.len() <= 1 {
        parts.first().copied().unwrap_or("").to_owned()
    } else {
        parts.iter().enumerate().map(|(i, p)| format!("Input {}:\n\n{}", i + 1, p)).collect::<Vec<_>>().join("\n\n")
    };
    js_slice(&text, WORKFLOW_STEP_INPUT_LIMIT)
}

/// `text.slice(0, limit)` with `limit` in UTF-16 units. A cut inside a surrogate pair cannot be written as a Rust
/// string: the lone high half is dropped (JS would keep it).
pub fn js_slice(text: &str, limit: usize) -> String {
    let mut units = 0;
    for (index, c) in text.char_indices() {
        units += c.len_utf16();
        if units > limit {
            return text[..index].to_owned();
        }
    }
    text.to_owned()
}

pub fn agent_step_text(workflow_title: &str, task: &str, input: &str) -> String {
    let task = js_trim(task);
    let task = if task.is_empty() { "Do this step of the workflow with the input below." } else { task };
    let text = format!("The workflow \"{workflow_title}\" gives you one step.\n\n{task}");
    if input.is_empty() { text } else { format!("{text}{AGENT_INPUT_BLOCK}{input}") }
}

pub fn agent_handoff_text(text: &str, files: usize) -> String {
    if files == 0 {
        return text.to_owned();
    }
    let note = if files == 1 {
        "The attached file comes from a step before this one. Use it as given: keep what it shows, and do not invent a substitute.".to_owned()
    } else {
        format!("The {files} attached files come from the steps before this one. Use them together as given: keep what they show, and do not invent a substitute.")
    };
    match text.find(AGENT_INPUT_BLOCK) {
        None => format!("{text}\n\n{note}"),
        Some(i) => format!("{}\n\n{}{}", &text[..i], note, &text[i..]),
    }
}

pub fn model_step_prompt(system: &str, prompt: &str, input: &str) -> String {
    let input = if input.is_empty() { String::new() } else { format!("--- input ---\n{input}") };
    [js_trim(system).to_owned(), js_trim(prompt).to_owned(), input]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub struct MediaSpecs {
    pub aspect: String,
    pub duration: f64,
    pub resolution: Option<String>,
    pub transparent: bool,
}

fn js_number_text(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 { format!("{}", n as i64) } else { format!("{n}") }
}

pub fn media_step_prompt(
    fields: &Map<String, Value>,
    kind: &str,
    input: &str,
    specs: &MediaSpecs,
    provider: &str,
) -> String {
    let ask = if matches!(provider, "sunra" | "higgsfield" | "codebot") {
        String::new()
    } else if kind == "video" {
        format!(
            "Make one video of {} seconds at {}, aspect ratio {}.",
            js_number_text(specs.duration),
            specs.resolution.as_deref().unwrap_or("720p"),
            specs.aspect
        )
    } else {
        let transparent = if !specs.transparent {
            ""
        } else if provider == "codex" {
            "Give it a transparent background: a cut-out PNG with clear pixels around the subject."
        } else {
            "Put the subject on one flat, solid background colour, with no shadow, floor, gradient or texture, and keep a margin around the subject. Use pure green #00FF00, or pure magenta #FF00FF when the subject is green. Do not use that colour in the subject."
        };
        [format!("Make one image, aspect ratio {}.", specs.aspect), transparent.to_owned()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let description = fields.get("prompt").and_then(Value::as_str).map_or("", js_trim).to_owned();
    let fallback = if !ask.is_empty() || !description.is_empty() || !input.is_empty() {
        String::new()
    } else {
        format!("Make one {kind} from the input pictures.")
    };
    let input = if input.is_empty() { String::new() } else { format!("--- input ---\n{input}") };
    [ask, description, input, fallback].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n")
}

/// `mediaImages`: `(role, attachmentId)` pairs.
pub fn media_images(fields: &Map<String, Value>, kind: &str, inputs: &[MediaInput]) -> Vec<(String, String)> {
    let frame = |name: &str| if kind == "video" { fields.get(name).and_then(Value::as_str) } else { None };
    let (first, last) = (frame("firstFrame"), frame("lastFrame"));
    let mut out = Vec::new();
    for input in inputs {
        if input.file {
            if kind == "video" {
                out.push(("file".to_owned(), input.attachment_id.clone()));
            }
            continue;
        }
        let mut roles = Vec::new();
        if Some(input.from.as_str()) == first {
            roles.push("first");
        }
        if Some(input.from.as_str()) == last {
            roles.push("last");
        }
        if roles.is_empty() {
            roles.push("reference");
        }
        out.extend(roles.into_iter().map(|r| (r.to_owned(), input.attachment_id.clone())));
    }
    out
}

pub fn media_voice(fields: &Map<String, Value>, kind: &str, model_has_voices: bool) -> Option<String> {
    let voice = fields.get("voice").and_then(Value::as_str)?;
    if kind != "video" || !model_has_voices {
        return None;
    }
    VIDEO_VOICES.contains(&voice).then(|| voice.to_owned())
}

pub fn media_account(fields: &Map<String, Value>) -> Option<String> {
    let a = fields.get("account").and_then(Value::as_str)?;
    (!a.is_empty() && a != DEFAULT_PROVIDER_ACCOUNT_ID).then(|| a.to_owned())
}

pub fn media_input_text(provider: &str, kind: &str, images: &[(String, String)], voice: Option<&str>) -> String {
    let paths = |role: &str| -> Vec<&str> { images.iter().filter(|i| i.0 == role).map(|i| i.1.as_str()).collect() };
    let references = paths("reference");
    if provider == "codex" {
        return if references.is_empty() {
            String::new()
        } else {
            "Use the attached pictures as references for the new image.".into()
        };
    }
    if kind == "image" {
        if references.is_empty() {
            return String::new();
        }
        let mut lines = vec!["Edit these pictures into the new image with the image_edit tool:".to_owned()];
        lines.extend(references.iter().map(|p| format!("- {p}")));
        return lines.join("\n");
    }
    if images.is_empty() && voice.is_none() {
        return String::new();
    }
    let mut lines = vec!["Make the video with the reference_to_video tool and these inputs:".to_owned()];
    if let Some(first) = paths("first").first() {
        lines.push(format!("- first_frame: {first}"));
    }
    if let Some(last) = paths("last").first() {
        lines.push(format!("- last_frame: {last}"));
    }
    if !references.is_empty() {
        lines.push("- images, in this order; refer to each in the prompt with its <IMAGE_n> tag:".into());
        lines.extend(references.iter().take(GROK_VIDEO_REFERENCE_LIMIT).map(|p| format!("  - {p}")));
    }
    if let Some(v) = voice {
        lines.push(format!("- voices: [\"{v}\"]; the person who speaks is <AUDIO_1> in the prompt."));
    }
    lines.join("\n")
}

pub fn condition_prompt(rule: &str, input: &str) -> String {
    let rule = js_trim(rule);
    let rule = if rule.is_empty() { "The input is not empty." } else { rule };
    let input = if input.is_empty() { "(empty)" } else { input };
    format!(
        "You judge one condition of a workflow. Read the input, then answer with one English word: yes or no. Answer in English also when the condition or the input uses another language.\n\nCondition: {rule}\n\n--- input ---\n{input}"
    )
}

pub fn condition_answer(text: &str) -> Option<&'static str> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"(?i)^[^a-z]*([a-z]+)").expect("regex"));
    let word = re.captures(js_trim(text))?.get(1)?.as_str().to_lowercase();
    match word.as_str() {
        "yes" | "true" => Some("yes"),
        "no" | "false" => Some("no"),
        _ => None,
    }
}
