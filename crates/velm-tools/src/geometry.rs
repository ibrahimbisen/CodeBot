//! Board geometry. A `Placement`'s `x, y` is the item's **centre** in world units, its `width × height` is scaled by
//! `scale`, and `rotation` is degrees clockwise (Velm `vellum-project/src/project.rs` `placement_bounds`). The tools
//! speak the same terms: `x, y` = centre, `width, height` = the size on the board.

use vellum_doc::{Board, ConnectorEnd, Item, ItemId, ItemKind, Placement};

/// An axis-aligned box: left, top, width, height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn from_center(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self { left: x - width / 2.0, top: y - height / 2.0, width, height }
    }

    pub fn right(&self) -> f64 {
        self.left + self.width
    }

    pub fn bottom(&self) -> f64 {
        self.top + self.height
    }

    pub fn center(&self) -> (f64, f64) {
        (self.left + self.width / 2.0, self.top + self.height / 2.0)
    }

    pub fn union(self, other: Rect) -> Rect {
        let left = self.left.min(other.left);
        let top = self.top.min(other.top);
        Rect { left, top, width: self.right().max(other.right()) - left, height: self.bottom().max(other.bottom()) - top }
    }

    pub fn inflate(self, by: f64) -> Rect {
        Rect { left: self.left - by, top: self.top - by, width: self.width + 2.0 * by, height: self.height + 2.0 * by }
    }

    /// The enclosing box of a placement, rotation and scale applied (`placement_bounds`).
    pub fn of(placement: &Placement) -> Rect {
        let (width, height) = placement.scaled_size();
        let (w, h) = if placement.rotation == 0.0 {
            (width, height)
        } else {
            let (sin, cos) = placement.rotation.to_radians().sin_cos();
            (width * cos.abs() + height * sin.abs(), width * sin.abs() + height * cos.abs())
        };
        Rect::from_center(placement.x, placement.y, w, h)
    }
}

/// Where an anchor (fractions of the box, `(0.5, 0.5)` = centre) sits in world space, rotation applied
/// (`vellum_connect::WidgetBounds::resolve`).
pub fn anchor_point(placement: &Placement, anchor: (f64, f64)) -> (f64, f64) {
    let (width, height) = placement.scaled_size();
    let (lx, ly) = ((anchor.0 - 0.5) * width, (anchor.1 - 0.5) * height);
    if placement.rotation == 0.0 {
        return (placement.x + lx, placement.y + ly);
    }
    let (sin, cos) = placement.rotation.to_radians().sin_cos();
    (placement.x + lx * cos - ly * sin, placement.y + lx * sin + ly * cos)
}

/// The edge midpoints a drawn connector attaches to, in tie-break order (`vellum_project::connector::ANCHORS`).
pub const EDGE_ANCHORS: [(f64, f64); 4] = [ConnectorEnd::TOP, ConnectorEnd::RIGHT, ConnectorEnd::BOTTOM, ConnectorEnd::LEFT];

/// The edge midpoint of `placement` that faces a world point (`vellum_project::connector::facing_anchor`): what the
/// app picks when a person drags a connector from one item to another.
pub fn facing_anchor(placement: &Placement, toward: (f64, f64)) -> (f64, f64) {
    EDGE_ANCHORS
        .into_iter()
        .min_by(|a, b| {
            let distance = |anchor: (f64, f64)| {
                let at = anchor_point(placement, anchor);
                (at.0 - toward.0).hypot(at.1 - toward.1)
            };
            distance(*a).total_cmp(&distance(*b))
        })
        .unwrap_or(ConnectorEnd::CENTER)
}

/// The smallest box a connector between two points can own (`vellum_project::connector::placement_for`), never zero
/// wide or high, because a free end is stored as a fraction of it.
pub fn connector_placement(from: (f64, f64), to: (f64, f64)) -> Placement {
    let (left, right) = (from.0.min(to.0), from.0.max(to.0));
    let (top, bottom) = (from.1.min(to.1), from.1.max(to.1));
    Placement::new((left + right) / 2.0, (top + bottom) / 2.0, (right - left).max(1.0), (bottom - top).max(1.0))
}

/// A world point as a free end's fraction of the connector's own box (`free_anchor`).
pub fn free_anchor(own: &Placement, world: (f64, f64)) -> (f64, f64) {
    let (width, height) = own.scaled_size();
    let (left, top) = (own.x - width / 2.0, own.y - height / 2.0);
    (((world.0 - left) / width.max(1.0)).clamp(0.0, 1.0), ((world.1 - top) / height.max(1.0)).clamp(0.0, 1.0))
}

/// Where a connector end is in the world: on its target when bound (and the target exists), else on its own box.
pub fn end_point(board: &Board, own: &Placement, end: &ConnectorEnd) -> (f64, f64) {
    let target = end.target.and_then(|id| board.item(id).ok()).map(|item| item.placement);
    anchor_point(target.as_ref().unwrap_or(own), end.anchor)
}

/// The box an item covers. A connector covers the box between its resolved ends.
pub fn item_rect(board: &Board, item: &Item) -> Rect {
    match &item.kind {
        ItemKind::Connector { start, end, .. } => {
            let a = end_point(board, &item.placement, start);
            let b = end_point(board, &item.placement, end);
            Rect { left: a.0.min(b.0), top: a.1.min(b.1), width: (a.0 - b.0).abs(), height: (a.1 - b.1).abs() }
        }
        _ => Rect::of(&item.placement),
    }
}

/// The box around the given items, or around everything on the board when `ids` is `None`.
pub fn bounds(board: &Board, ids: Option<&[ItemId]>) -> Option<Rect> {
    around(board, ids, item_rect)
}

pub fn seen_bounds(board: &Board, ids: Option<&[ItemId]>) -> Option<Rect> {
    around(board, ids, seen_rect)
}

fn around(board: &Board, ids: Option<&[ItemId]>, rect: impl Fn(&Board, &Item) -> Rect) -> Option<Rect> {
    let items = match ids {
        Some(ids) => ids.iter().filter_map(|id| board.item(*id).ok()).collect::<Vec<_>>(),
        None => board.items().ok()?,
    };
    items.iter().filter(|item| !matches!(item.kind, ItemKind::Group)).map(|item| rect(board, item)).reduce(Rect::union)
}

pub fn seen_rect(board: &Board, item: &Item) -> Rect {
    match item.kind {
        ItemKind::Sticky { .. } if item.placement.rotation == 0.0 => paper(Rect::of(&item.placement)),
        _ => item_rect(board, item),
    }
}

const NOTE_BOXES: [(f64, f64); 2] = [(199.0, 228.0), (350.0, 228.0)];
const NOTE_EDGES: (f64, f64, f64) = (9.4, 9.0, 32.0);

pub fn paper(note: Rect) -> Rect {
    let shape = note.width / note.height;
    let ours = NOTE_BOXES.iter().any(|(width, height)| (shape / (width / height) - 1.0).abs() <= 0.012);
    if !ours {
        return note;
    }
    let k = note.height / NOTE_BOXES[0].1;
    let (side, above, below) = NOTE_EDGES;
    Rect {
        left: note.left + side * k,
        top: note.top + above * k,
        width: note.width - side * 2.0 * k,
        height: note.height - (above + below) * k,
    }
}

/// One decimal place, which is finer than anything a board shows.
pub fn round(value: f64) -> f64 {
    let rounded = (value * 10.0).round() / 10.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// An anchor's name, or its two fractions.
pub fn anchor_name(anchor: (f64, f64)) -> serde_json::Value {
    let named = [
        ("top", ConnectorEnd::TOP),
        ("right", ConnectorEnd::RIGHT),
        ("bottom", ConnectorEnd::BOTTOM),
        ("left", ConnectorEnd::LEFT),
        ("center", ConnectorEnd::CENTER),
    ];
    for (name, at) in named {
        if (anchor.0 - at.0).abs() < 1e-6 && (anchor.1 - at.1).abs() < 1e-6 {
            return name.into();
        }
    }
    serde_json::json!([round(anchor.0 * 1000.0) / 1000.0, round(anchor.1 * 1000.0) / 1000.0])
}

pub const ANCHOR_NAMES: &[&str] = &["auto", "top", "right", "bottom", "left", "center"];

/// A named anchor; `auto` is `None` (face the other end).
pub fn anchor_of(name: &str) -> Option<(f64, f64)> {
    match name {
        "top" => Some(ConnectorEnd::TOP),
        "right" => Some(ConnectorEnd::RIGHT),
        "bottom" => Some(ConnectorEnd::BOTTOM),
        "left" => Some(ConnectorEnd::LEFT),
        "center" => Some(ConnectorEnd::CENTER),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_follow_rotation() {
        let p = Placement::new(0.0, 0.0, 100.0, 50.0);
        assert_eq!(anchor_point(&p, ConnectorEnd::RIGHT), (50.0, 0.0));
        let turned = Placement { rotation: 90.0, ..p };
        let (x, y) = anchor_point(&turned, ConnectorEnd::RIGHT);
        assert!(x.abs() < 1e-9 && (y - 50.0).abs() < 1e-9, "{x} {y}");
    }

    #[test]
    fn two_boxes_side_by_side_join_by_their_facing_edges() {
        let left = Placement::new(0.0, 0.0, 100.0, 100.0);
        let right = Placement::new(300.0, 0.0, 100.0, 100.0);
        assert_eq!(facing_anchor(&left, (right.x, right.y)), ConnectorEnd::RIGHT);
        assert_eq!(facing_anchor(&right, (left.x, left.y)), ConnectorEnd::LEFT);
    }

    #[test]
    fn a_free_end_round_trips_through_its_box() {
        let own = connector_placement((10.0, 20.0), (110.0, 20.0));
        assert_eq!(own.height, 1.0);
        let a = free_anchor(&own, (10.0, 20.0));
        let back = anchor_point(&own, a);
        assert!((back.0 - 10.0).abs() < 1e-9 && (back.1 - 20.0).abs() < 1e-9, "{back:?}");
    }

    #[test]
    fn a_rotated_box_encloses_its_corners() {
        let r = Rect::of(&Placement { rotation: 90.0, ..Placement::new(0.0, 0.0, 200.0, 100.0) });
        assert!((r.width - 100.0).abs() < 1e-9 && (r.height - 200.0).abs() < 1e-9);
    }
}
