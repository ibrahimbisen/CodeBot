//! Mind maps: the app's `MindMapModel` (`crates/vellum-app/src/mindmap.rs`) stored as a serde_json token. The model
//! is spelled again here, field for field and with the same serde attributes, because it lives in `vellum-app`, which
//! this crate cannot link. Node ids read as `<slot>v<generation>` (`3v0`), the model's own ids.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use vellum_mindmap::layout::{Axis, Direction};
use vellum_mindmap::{ConnectorShape, LayoutKind, LayoutOptions, MindMap, Node, NodeId, Size};

use crate::answer::{Failure, Outcome};
use crate::args::{Obj, index_path};
use crate::measure::{LEADING, extent};

/// `vellum_app::mindmap::MindMapModel`, byte for byte on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MindMapModel {
    pub map: MindMap,
    #[serde(default)]
    pub kind: LayoutKind,
    #[serde(default)]
    pub connectors: ConnectorShape,
}

pub const LAYOUTS: &[&str] = &["right", "left", "down", "up", "balanced", "balanced_vertical", "radial"];
pub const CONNECTORS: &[&str] = &["curve", "elbow", "straight"];
const MAX_NODES: usize = 1000;
const MAX_DEPTH: usize = 12;
const MAX_TEXT: usize = 500;

/// The fields a mind map item takes when it is made.
pub const ADD_FIELDS: &[&str] = &["root", "layout", "connectors"];
/// The fields of an update's `mindmap` object.
pub const EDIT_FIELDS: &[&str] = &["layout", "connectors", "add", "update", "remove"];

const ROOT_WORDS: f64 = 16.0;
const WORDS: f64 = 14.0;
const ROOT_SIDES: (f64, f64) = (48.0, 26.0);
const SIDES: (f64, f64) = (16.0, 10.0);
const LEAST_WIDE: f64 = 40.0;
const SIBLINGS: f64 = 6.0;
const BRANCHES: f64 = 20.0;
const LEVELS: f64 = 64.0;

pub fn encode(model: &MindMapModel) -> String {
    serde_json::to_string(model).unwrap_or_default()
}

pub fn decode(token: &str) -> Option<MindMapModel> {
    serde_json::from_str(token).ok()
}

fn layout_of(name: &str) -> LayoutKind {
    match name {
        "left" => LayoutKind::Tree { direction: Direction::Left },
        "down" => LayoutKind::Tree { direction: Direction::Down },
        "up" => LayoutKind::Tree { direction: Direction::Up },
        "balanced" => LayoutKind::Balanced { axis: Axis::Horizontal },
        "balanced_vertical" => LayoutKind::Balanced { axis: Axis::Vertical },
        // The app's radial: a full turn from the right.
        "radial" => LayoutKind::Radial { start_angle: 0.0, sweep: std::f64::consts::TAU },
        _ => LayoutKind::Tree { direction: Direction::Right },
    }
}

fn layout_name(kind: &LayoutKind) -> &'static str {
    match kind {
        LayoutKind::Tree { direction: Direction::Right } => "right",
        LayoutKind::Tree { direction: Direction::Left } => "left",
        LayoutKind::Tree { direction: Direction::Down } => "down",
        LayoutKind::Tree { direction: Direction::Up } => "up",
        LayoutKind::Balanced { axis: Axis::Horizontal } => "balanced",
        LayoutKind::Balanced { axis: Axis::Vertical } => "balanced_vertical",
        LayoutKind::Radial { .. } => "radial",
    }
}

fn connectors_of(name: &str) -> ConnectorShape {
    match name {
        "elbow" => ConnectorShape::Elbow,
        "straight" => ConnectorShape::Straight,
        _ => ConnectorShape::Curve,
    }
}

fn connectors_name(shape: ConnectorShape) -> &'static str {
    match shape {
        ConnectorShape::Straight => "straight",
        ConnectorShape::Elbow => "elbow",
        ConnectorShape::Curve => "curve",
    }
}

/// `3v0`.
pub fn node_name(id: NodeId) -> String {
    let value = serde_json::to_value(id).unwrap_or_default();
    format!("{}v{}", value["index"], value["generation"])
}

fn node_from_name(name: &str) -> Option<NodeId> {
    let (index, generation) = name.split_once('v')?;
    let index: u32 = index.parse().ok()?;
    let generation: u32 = generation.parse().ok()?;
    serde_json::from_value(json!({ "index": index, "generation": generation })).ok()
}

/// A node by id (`3v0`), `root`, or exact text.
fn node(map: &MindMap, reference: &str, path: &str) -> Outcome<NodeId> {
    if reference == "root" {
        return Ok(map.root());
    }
    if let Some(id) = node_from_name(reference).filter(|id| map.contains(*id)) {
        return Ok(id);
    }
    let named: Vec<NodeId> = map.subtree(map.root()).into_iter().filter(|id| map.get(*id).is_some_and(|n| n.text == reference)).collect();
    match named.as_slice() {
        [one] => Ok(*one),
        [] => Err(Failure::new(format!("{path}: there is no node \"{reference}\" in this mind map."))),
        _ => Err(Failure::new(format!("{path}: more than one node says \"{reference}\"; use its id."))),
    }
}

/// `{text, children?}` under `parent`, recursively.
fn grow(map: &mut MindMap, parent: NodeId, spec: &Obj<'_>, index: Option<usize>, depth: usize) -> Outcome<NodeId> {
    if depth > MAX_DEPTH {
        return Err(Failure::new(format!("{}: a mind map can be at most {MAX_DEPTH} levels deep.", spec.path())));
    }
    if map.node_count() >= MAX_NODES {
        return Err(Failure::new(format!("{}: a mind map can hold at most {MAX_NODES} nodes.", spec.path())));
    }
    let text = spec.req_text("text", MAX_TEXT)?;
    let node = Node::new(text);
    let id = match index {
        Some(index) => map.insert_child(parent, index.min(map.children(parent).len()), node),
        None => map.add_child(parent, node),
    }
    .map_err(|e| Failure::new(format!("{}: {e}.", spec.path())))?;
    children(map, id, spec, depth)?;
    Ok(id)
}

fn children(map: &mut MindMap, parent: NodeId, spec: &Obj<'_>, depth: usize) -> Outcome<()> {
    if let Some(children) = spec.arr_len("children", 0, MAX_NODES)? {
        for (i, child) in children.iter().enumerate() {
            let child = Obj::at(child, index_path(spec.path(), "children", i))?;
            child.allow(&["text", "children"])?;
            grow(map, parent, &child, None, depth + 1)?;
        }
    }
    Ok(())
}

/// A new mind map from `root: {text, children: [...]}` (default: one "Central idea" node), `layout` and `connectors`.
pub fn build(spec: &Obj<'_>) -> Outcome<MindMapModel> {
    let mut map = MindMap::with_root(Node::new("Central idea"));
    if let Some(root) = spec.obj("root")? {
        root.allow(&["text", "children"])?;
        let text = root.req_text("text", MAX_TEXT)?;
        let id = map.root();
        if let Some(node) = map.get_mut(id) {
            node.text = text.to_owned();
        }
        children(&mut map, id, &root, 0)?;
    }
    Ok(MindMapModel {
        map,
        kind: spec.choice("layout", LAYOUTS)?.map_or_else(LayoutKind::default, layout_of),
        connectors: spec.choice("connectors", CONNECTORS)?.map_or_else(ConnectorShape::default, connectors_of),
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Natural {
    pub size: (f64, f64),
    pub root: (f64, f64),
}

pub fn natural(model: &MindMapModel) -> Natural {
    let mut map = model.map.clone();
    let root = map.root();
    for id in map.visible_nodes() {
        let Some(node) = map.get_mut(id) else { continue };
        let (words, sides) = if id == root { (ROOT_WORDS, ROOT_SIDES) } else { (WORDS, SIDES) };
        let (wide, high) = extent(&node.text, words, node.style.bold, None);
        node.size = Size::new((wide + sides.0).max(LEAST_WIDE), high.max(words * LEADING) + sides.1);
    }
    let layout = map.layout(&LayoutOptions {
        kind: model.kind,
        sibling_gap: SIBLINGS,
        subtree_gap: BRANCHES,
        level_gap: LEVELS,
        ..LayoutOptions::default()
    });
    let (Some(all), Some(first)) = (layout.bounds(), layout.rect(root)) else {
        return Natural { size: (LEAST_WIDE, WORDS * LEADING), root: (0.0, 0.0) };
    };
    let first = first.centre();
    Natural {
        size: (all.width().max(1.0).ceil(), all.height().max(1.0).ceil()),
        root: (first.x - all.min.x, first.y - all.min.y),
    }
}

/// Applies an update's `mindmap` object: `layout`, `connectors`, then `remove`, `add` and `update`.
pub fn edit(model: &mut MindMapModel, spec: &Obj<'_>) -> Outcome<()> {
    spec.allow(EDIT_FIELDS)?;
    let error = |e: vellum_mindmap::MindMapError| Failure::new(format!("{}: {e}.", spec.path()));
    if let Some(layout) = spec.choice("layout", LAYOUTS)? {
        model.kind = layout_of(layout);
    }
    if let Some(connectors) = spec.choice("connectors", CONNECTORS)? {
        model.connectors = connectors_of(connectors);
    }
    let map = &mut model.map;
    if let Some(remove) = spec.strings("remove", 1, MAX_NODES)? {
        for (i, reference) in remove.into_iter().enumerate() {
            let path = format!("{}[{i}]", spec.path_of("remove"));
            let id = node(map, reference, &path)?;
            if id == map.root() {
                return Err(Failure::new(format!("{path}: the root cannot be removed; delete the item instead.")));
            }
            map.remove_subtree(id).map_err(error)?;
        }
    }
    if let Some(add) = spec.arr_len("add", 1, MAX_NODES)? {
        for (i, entry) in add.iter().enumerate() {
            let entry = Obj::at(entry, index_path(spec.path(), "add", i))?;
            entry.allow(&["parent", "text", "index", "children"])?;
            let parent = node(map, entry.str("parent")?.unwrap_or("root"), &entry.path_of("parent"))?;
            let index = entry.int_in("index", 0, MAX_NODES as i64)?.map(|n| n as usize);
            let depth = map.depth(parent).unwrap_or(0) + 1;
            grow(map, parent, &entry, index, depth)?;
        }
    }
    if let Some(update) = spec.arr_len("update", 1, MAX_NODES)? {
        for (i, entry) in update.iter().enumerate() {
            let entry = Obj::at(entry, index_path(spec.path(), "update", i))?;
            entry.allow(&["node", "text", "parent", "index", "collapsed"])?;
            let id = node(map, entry.req_str("node")?, &entry.path_of("node"))?;
            if let Some(text) = entry.text("text", MAX_TEXT, true)?
                && let Some(found) = map.get_mut(id)
            {
                found.text = text.to_owned();
            }
            let index = entry.int_in("index", 0, MAX_NODES as i64)?.map(|n| n as usize);
            if let Some(parent) = entry.str("parent")? {
                let parent = node(map, parent, &entry.path_of("parent"))?;
                map.reparent(id, parent, index).map_err(error)?;
            } else if let Some(index) = index {
                let parent = map.parent(id).ok_or_else(|| {
                    Failure::new(format!("{}: the root has no siblings to move among.", entry.path()))
                })?;
                map.reparent(id, parent, Some(index)).map_err(error)?;
            }
            if let Some(collapsed) = entry.bool("collapsed")? {
                map.set_collapsed(id, collapsed).map_err(error)?;
            }
        }
    }
    Ok(())
}

fn tree(map: &MindMap, id: NodeId, depth: usize) -> Value {
    let Some(found) = map.get(id) else { return Value::Null };
    let mut out = json!({ "id": node_name(id), "text": found.text });
    if found.collapsed {
        out["collapsed"] = true.into();
    }
    let kids = map.children(id);
    // A token from disk is not trusted to be acyclic or shallow.
    if !kids.is_empty() && depth < 64 {
        out["children"] = kids.iter().map(|kid| tree(map, *kid, depth + 1)).collect::<Vec<_>>().into();
    }
    out
}

pub fn summary(model: &MindMapModel) -> Value {
    json!({
        "layout": layout_name(&model.kind),
        "connectors": connectors_name(model.connectors),
        "nodes": model.map.node_count(),
        "root": tree(&model.map, model.map.root(), 0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_map_is_built_edited_and_read_with_stable_ids() {
        let spec = json!({ "root": { "text": "Plan", "children": [{ "text": "A", "children": [{ "text": "A1" }] }, { "text": "B" }] }, "layout": "balanced" });
        let mut model = build(&Obj::at(&spec, "items[0]").unwrap()).unwrap();
        let read = summary(&decode(&encode(&model)).unwrap());
        assert_eq!(read["layout"], "balanced");
        assert_eq!(read["root"]["text"], "Plan");
        assert_eq!(read["root"]["children"][0]["children"][0]["text"], "A1");
        let b = read["root"]["children"][1]["id"].as_str().unwrap().to_owned();

        let change = json!({
            "add": [{ "parent": b, "text": "B1" }, { "text": "C", "children": [{ "text": "C1" }] }],
            "update": [{ "node": "A1", "parent": "C" }, { "node": "A", "text": "Alpha", "collapsed": true }],
            "remove": ["B"]
        });
        // "B" is removed first, so the add under its id must fail cleanly.
        assert!(edit(&mut model.clone(), &Obj::at(&change, "m").unwrap()).is_err());
        let change = json!({
            "add": [{ "parent": b, "text": "B1" }, { "text": "C", "children": [{ "text": "C1" }] }],
            "update": [{ "node": "A1", "parent": "C", "index": 0 }, { "node": "A", "text": "Alpha", "collapsed": true }],
            "layout": "down", "connectors": "elbow"
        });
        edit(&mut model, &Obj::at(&change, "m").unwrap()).unwrap();
        let read = summary(&model);
        assert_eq!(read["layout"], "down");
        assert_eq!(read["connectors"], "elbow");
        assert_eq!(read["root"]["children"][0]["text"], "Alpha");
        assert_eq!(read["root"]["children"][0]["collapsed"], true);
        assert_eq!(read["root"]["children"][1]["children"][0]["text"], "B1");
        let c = &read["root"]["children"][2];
        assert_eq!(c["text"], "C");
        assert_eq!(c["children"][0]["text"], "A1");
        assert_eq!(c["children"][1]["text"], "C1");
        assert_eq!(read["nodes"], 7);
    }

    /// The app reads a token that has only the tree, and so must this.
    #[test]
    fn a_token_with_only_the_tree_opens() {
        let spec = json!({});
        let model = build(&Obj::at(&spec, "i").unwrap()).unwrap();
        let bare = json!({ "map": serde_json::to_value(&model.map).unwrap() }).to_string();
        assert_eq!(decode(&bare).unwrap().kind, LayoutKind::default());
    }

    #[test]
    fn every_layout_reads_back_by_its_name() {
        for name in LAYOUTS {
            assert_eq!(layout_name(&layout_of(name)), *name);
        }
        for name in CONNECTORS {
            assert_eq!(connectors_name(connectors_of(name)), *name);
        }
    }
}
