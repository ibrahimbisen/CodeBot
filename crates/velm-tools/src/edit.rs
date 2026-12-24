//! Changing, deleting and arranging items that are already on a board.
//!
//! The app's rules (`vellum-app`): a frame or group moves with everything on it; an item moved onto or off a frame
//! is re-filed by where its centre lands (`ActiveState::reframe`); a locked item is left alone; deleting a frame
//! deletes what is on it (`Editor::delete_selection`).

use std::collections::HashSet;

use serde_json::{Value, json};
use vellum_doc::{Align, Board, ConnectorEnd, Item, ItemId, ItemKind, Placement, StyledText};

use crate::answer::{Failure, Outcome};
use crate::args::Obj;
use crate::geometry::{self, Rect};
use crate::images::{self, Picture, Source};
use crate::items::{self, ARROWS, DASHES, EndAt, FRAME_PADDING, ROUTINGS, Target};
use crate::layout::{self, Arrangement, Kind};
use crate::look::{self, Look};
use crate::measure;
use crate::shapes;
use crate::widgets::{chart, kanban, mindmap, table};

pub const MAX_CHANGES: usize = 200;
pub const MAX_DELETE: usize = 500;

pub const FIELDS: &[&str] = &[
    "id",
    "x",
    "y",
    "dx",
    "dy",
    "width",
    "height",
    "rotation",
    "text",
    "title",
    "shape",
    "frame",
    "z",
    "from",
    "to",
    "from_anchor",
    "to_anchor",
    "start_arrow",
    "end_arrow",
    "routing",
    "dash",
    "thickness",
    "label",
    "labels",
    "table",
    "chart",
    "kanban",
    "mindmap",
    "url",
    "path",
    "data",
    "asset_id",
    "description",
    "color",
    "text_color",
    "border_color",
    "border_width",
    "font_size",
    "align",
    "opacity",
    "locked",
];

/// One `items[i]` of `velm_update_items`, checked for shape; what applies to which kind is checked against the item.
pub struct Change<'a> {
    pub spec: Obj<'a>,
    pub id: ItemId,
    pub look: Look,
}

pub fn read_change<'a>(spec: Obj<'a>) -> Outcome<Change<'a>> {
    spec.allow(FIELDS)?;
    let id = items::item_id(spec.req_str("id")?, &spec.path_of("id"))?;
    if (spec.has("x") || spec.has("y")) && (spec.has("dx") || spec.has("dy")) {
        return Err(Failure::new(format!("{}: give x and y, or dx and dy, not both.", spec.path())));
    }
    let look = look::read(&spec, true)?;
    Ok(Change { spec, id, look })
}

fn refuse(change: &Change<'_>, item: &Item, field: &str) -> Failure {
    Failure::new(format!("{} does not apply to {} item.", change.spec.path_of(field), look::a_type(&item.kind)))
}

fn text_of(kind: &mut ItemKind) -> Option<&mut StyledText> {
    match kind {
        ItemKind::Sticky { text, .. } | ItemKind::Text { text } | ItemKind::Shape { text, .. } => Some(text),
        ItemKind::Frame { title, .. } | ItemKind::AgentNote { title, .. } => Some(title),
        ItemKind::Agent { label, .. } => Some(label),
        _ => None,
    }
}

/// Moves an item and everything on it.
fn translate_tree(board: &mut Board, id: ItemId, dx: f64, dy: f64) -> Outcome<()> {
    if dx == 0.0 && dy == 0.0 {
        return Ok(());
    }
    for each in std::iter::once(id).chain(board.descendants(id)) {
        board.translate(each, dx, dy).map_err(doc)?;
    }
    Ok(())
}

pub fn doc(error: vellum_doc::DocError) -> Failure {
    Failure::new(format!("Velm refused the change: {error}."))
}

/// The box an item covers, a group by what is in it.
fn rect_of(board: &Board, item: &Item) -> Rect {
    match item.kind {
        ItemKind::Group => geometry::bounds(board, Some(&board.descendants(item.id))).unwrap_or_else(|| Rect::of(&item.placement)),
        _ => geometry::item_rect(board, item),
    }
}

const LEAST_AIR: f64 = 0.75;

fn seen_of(board: &Board, item: &Item) -> Rect {
    match item.kind {
        ItemKind::Group => {
            geometry::seen_bounds(board, Some(&board.descendants(item.id))).unwrap_or_else(|| Rect::of(&item.placement))
        }
        _ => geometry::seen_rect(board, item),
    }
}

fn resize(placement: &mut Placement, size: (f64, f64), corner: (f64, f64)) {
    let was = placement.scaled_size();
    let (dx, dy) = (corner.0 + (size.0 - was.0) / 2.0, corner.1 + (size.1 - was.1) / 2.0);
    let (sin, cos) = placement.rotation.to_radians().sin_cos();
    placement.x += dx * cos - dy * sin;
    placement.y += dx * sin + dy * cos;
    placement.width = size.0 / placement.scale;
    placement.height = size.1 / placement.scale;
}

/// After a move: the frame the item's centre now lands on, as the app files a dragged item. Only loose items and
/// items already on a frame are re-filed; a frame or a connector never is, and a group's member stays in its group.
pub fn refile(board: &mut Board, id: ItemId) -> Outcome<Option<Option<ItemId>>> {
    let item = board.item(id).map_err(doc)?;
    if matches!(item.kind, ItemKind::Frame { .. } | ItemKind::Connector { .. }) {
        return Ok(None);
    }
    if let Some(parent) = item.parent
        && !board.item(parent).is_ok_and(|p| matches!(p.kind, ItemKind::Frame { .. }))
    {
        return Ok(None);
    }
    let centre = rect_of(board, &item).center();
    let mut except = vec![id];
    except.extend(board.descendants(id));
    let home = items::home_frame(board, centre, &except);
    if home == item.parent {
        return Ok(None);
    }
    board.reparent(id, home).map_err(doc)?;
    Ok(Some(home))
}

/// A free place on a frame below what is already on it, growing the frame (right and down) when the item does not fit.
fn spot_on_frame(board: &mut Board, frame: ItemId, size: (f64, f64), except: ItemId) -> Outcome<(f64, f64)> {
    let placement = board.item(frame).map_err(doc)?.placement;
    let rect = Rect::of(&placement);
    let others: Vec<ItemId> = board
        .children(Some(frame))
        .into_iter()
        .filter(|c| *c != except && board.item(*c).is_ok_and(|i| !matches!(i.kind, ItemKind::Connector { .. })))
        .collect();
    let top = geometry::seen_bounds(board, Some(&others)).map_or(rect.top + FRAME_PADDING, |b| b.bottom() + layout::DEFAULT_GAP);
    let centre = (rect.left + FRAME_PADDING + size.0 / 2.0, top.max(rect.top + FRAME_PADDING) + size.1 / 2.0);
    let needed = rect.union(Rect::from_center(centre.0, centre.1, size.0, size.1).inflate(FRAME_PADDING));
    if needed != rect {
        grow_to(board, frame, needed)?;
    }
    Ok(centre)
}

/// Grows a frame to `needed`, keeping its top-left corner.
fn grow_to(board: &mut Board, frame: ItemId, needed: Rect) -> Outcome<()> {
    let placement = board.item(frame).map_err(doc)?.placement;
    let rect = Rect::of(&placement);
    let grown = Rect { left: rect.left, top: rect.top, width: needed.right().max(rect.right()) - rect.left, height: needed.bottom().max(rect.bottom()) - rect.top };
    let (cx, cy) = grown.center();
    board
        .set_placement(frame, Placement { x: cx, y: cy, width: grown.width / placement.scale, height: grown.height / placement.scale, ..placement })
        .map_err(doc)
}

/// What one change did, for the answer.
#[derive(Debug, Default)]
pub struct Changed {
    pub refiled: Option<Option<ItemId>>,
    pub grew: bool,
}

/// Applies one change. `pictures` holds the loaded picture for a change that replaces an image.
pub fn apply(board: &mut Board, change: &Change<'_>, picture: Option<&Picture>) -> Outcome<Changed> {
    let spec = &change.spec;
    let id = change.id;
    let item = board.item(id).map_err(|_| items::no_item(id, &spec.path_of("id")))?;
    let mut out = Changed::default();

    if item.style.locked && change.look.locked != Some(false) {
        return Err(Failure::new(format!(
            "{}: {id} is locked. If the user asked for this change, add \"locked\": false to unlock it in the same update.",
            spec.path()
        )));
    }

    let connector = matches!(item.kind, ItemKind::Connector { .. });
    let mut kind = item.kind.clone();
    let mut style = item.style.clone();
    let mut placement = item.placement;

    // Words.
    if let Some(text) = items::styled(spec, "text")? {
        match &mut kind {
            ItemKind::Sticky { text: t, .. } | ItemKind::Text { text: t } | ItemKind::Shape { text: t, .. } => *t = text,
            _ => return Err(refuse(change, &item, "text")),
        }
    }
    if let (ItemKind::Text { text: was }, ItemKind::Text { text: now }) = (&item.kind, &kind)
        && !spec.has("height")
        && let Some(size) = change.look.font_size.unwrap_or(item.style.font_size)
        && (was != now || change.look.font_size.is_some() || spec.has("width"))
    {
        let given = spec.num_in("width", 1.0, 100_000.0)?;
        let before = item.style.font_size.map(|size| measure::text_box(was, size, None).0);
        let held = placement.scaled_size().0;
        let free = before.is_some_and(|width| (width - held).abs() <= size * 0.1);
        let wide = given.or((!free).then_some(held));
        let next = measure::text_box(now, size, wide);
        let held_at = match change.look.align.unwrap_or(item.style.align) {
            Some(Align::Center) => 0.5,
            Some(Align::Right) => 1.0,
            _ => 0.0,
        };
        resize(&mut placement, next, ((held - next.0) * held_at, 0.0));
    }
    if spec.has("title") {
        match &mut kind {
            ItemKind::Frame { title, .. } => *title = items::styled(spec, "title")?.unwrap_or_default(),
            ItemKind::LinkPreview { title, .. } => *title = spec.text("title", 1000, false)?.map(str::to_owned),
            ItemKind::Kanban { .. } => {
                return Err(Failure::new(format!(
                    "{}: a kanban's title is set with kanban: {{\"title\": …}}.",
                    spec.path_of("title")
                )));
            }
            _ => return Err(refuse(change, &item, "title")),
        }
    }
    if let Some(name) = spec.str("shape")? {
        let ItemKind::Shape { form, .. } = &mut kind else { return Err(refuse(change, &item, "shape")) };
        let shape = shapes::from_name(name).ok_or_else(|| {
            Failure::new(format!("{} must be one of {}.", spec.path_of("shape"), shapes::NAMES.join(", ")))
        })?;
        *form = shapes::encode(&shape);
    }

    // Link cards and pictures.
    match &mut kind {
        ItemKind::LinkPreview { url, description, provider, .. } => {
            if let Some(new) = items::link_url(spec)? {
                *provider = vellum_link::provider_for(&new);
                *url = Some(new);
            }
            if spec.has("description") {
                *description = spec.text("description", 4000, false)?.map(str::to_owned);
            }
        }
        ItemKind::Image { asset_id, crop } => {
            if picture.is_none() && names_a_picture(change) {
                // The item became an image after its picture was looked for; the next try finds it.
                return Err(Failure::new(format!("{}: the new picture was not loaded. Try again.", spec.path())));
            }
            if let Some(picture) = picture {
                *asset_id = picture.asset_id.clone();
                *crop = None;
                // The new picture keeps the box's width and takes its own shape.
                let (pw, ph) = (f64::from(picture.pixels.0.max(1)), f64::from(picture.pixels.1.max(1)));
                placement.height = placement.width * ph / pw;
            }
        }
        _ => {}
    }
    let fields: &[&str] = match item.kind {
        ItemKind::LinkPreview { .. } => &["path", "data", "asset_id"],
        ItemKind::Image { .. } => &["description"],
        _ => &["url", "description", "path", "data", "asset_id"],
    };
    if let Some(field) = fields.iter().find(|f| spec.has(f)) {
        return Err(refuse(change, &item, field));
    }

    // Widgets.
    for (key, fits) in [
        ("table", matches!(kind, ItemKind::Table { .. })),
        ("chart", matches!(kind, ItemKind::Chart { .. })),
        ("kanban", matches!(kind, ItemKind::Kanban { .. })),
        ("mindmap", matches!(kind, ItemKind::MindMap { .. })),
    ] {
        let Some(edit) = spec.obj(key)? else { continue };
        if !fits {
            return Err(refuse(change, &item, key));
        }
        let unreadable = || {
            Failure::new(format!(
                "{}: this {key}'s content is in a form this Velm version cannot read, so it is not changed.",
                spec.path_of(key)
            ))
        };
        let (cw, ch) = placement.scaled_size();
        let followed = match &mut kind {
            ItemKind::Table { model } => {
                let mut t = table::decode(model).ok_or_else(unreadable)?;
                let (columns, needed) = (t.column_count(), table::natural_size(&t, Some(cw)).1);
                table::edit(&mut t, &edit)?;
                *model = table::encode(&t);
                let width = cw * t.column_count() as f64 / columns.max(1) as f64;
                let needs = table::natural_size(&t, Some(width)).1;
                Some(((width, (ch * needs / needed).max(needs * LEAST_AIR)), (0.0, 0.0)))
            }
            ItemKind::Chart { spec: token } => {
                let mut c = chart::decode(token).ok_or_else(unreadable)?;
                chart::edit(&mut c, &edit)?;
                *token = chart::encode(&c);
                None
            }
            ItemKind::Kanban { board: token } => {
                let mut k = kanban::decode(token).ok_or_else(unreadable)?;
                let (columns, needed) = (k.columns().len(), kanban::natural_size(&k, Some(cw)).1);
                kanban::edit(&mut k, &edit)?;
                *token = kanban::encode(&k);
                let width = kanban::wider(cw, columns, k.columns().len());
                let needs = kanban::natural_size(&k, Some(width)).1;
                Some(((width, if ch > needed + 1.0 { ch.max(needs) } else { needs }), (0.0, 0.0)))
            }
            ItemKind::MindMap { model } => {
                let mut m = mindmap::decode(model).ok_or_else(unreadable)?;
                let was = mindmap::natural(&m);
                mindmap::edit(&mut m, &edit)?;
                *model = mindmap::encode(&m);
                let now = mindmap::natural(&m);
                let k = (cw / was.size.0).min(ch / was.size.1);
                let corner = |side: f64, own: f64, then: f64, next: f64| (side - own * k) / 2.0 + (then - next) * k;
                Some((
                    (now.size.0 * k, now.size.1 * k),
                    (corner(cw, was.size.0, was.root.0, now.root.0), corner(ch, was.size.1, was.root.1, now.root.1)),
                ))
            }
            _ => None,
        };
        if let Some((size, corner)) = followed
            && !spec.has("width")
            && !spec.has("height")
            && ((size.0 - cw).abs() > 0.5 || (size.1 - ch).abs() > 0.5)
        {
            resize(&mut placement, size, corner);
            out.grew = size.0 > cw + 0.5 || size.1 > ch + 0.5;
        }
    }

    // Connectors.
    if connector {
        rebuild_connector(board, &mut kind, &mut placement, spec)?;
    } else {
        for field in [
            "from", "to", "from_anchor", "to_anchor", "start_arrow", "end_arrow", "routing", "dash", "thickness", "label", "labels",
        ] {
            if spec.has(field) {
                return Err(refuse(change, &item, field));
            }
        }
    }

    look::apply(&change.look, &mut kind, &mut style, spec.path())?;

    // Size and turn.
    if connector {
        for field in ["x", "y", "dx", "dy", "width", "height", "rotation", "frame"] {
            if spec.has(field) {
                return Err(Failure::new(format!(
                    "{}: a connector follows its ends; change from and to instead.",
                    spec.path_of(field)
                )));
            }
        }
    }
    if let Some(width) = spec.num_in("width", 1.0, 100_000.0)? {
        placement.width = width / placement.scale;
    }
    if let Some(height) = spec.num_in("height", 1.0, 100_000.0)? {
        placement.height = height / placement.scale;
    }
    if let Some(rotation) = spec.num_in("rotation", -360.0, 360.0)? {
        if matches!(item.kind, ItemKind::Group) {
            return Err(refuse(change, &item, "rotation"));
        }
        placement.rotation = rotation;
    }

    // Write what changed: kind (or only its words), style, size.
    if kind != item.kind {
        let mut words_only = item.kind.clone();
        let new_words = text_of(&mut kind).cloned();
        if let (Some(slot), Some(words)) = (text_of(&mut words_only), new_words.clone()) {
            *slot = words;
        }
        match new_words {
            Some(words) if words_only == kind => board.set_text(id, words).map_err(doc)?,
            _ => board.set_kind(id, kind).map_err(doc)?,
        }
    }
    if style != item.style {
        board.set_style(id, style).map_err(doc)?;
    }
    let sized = Placement { x: item.placement.x, y: item.placement.y, ..placement };
    if sized != item.placement {
        board.set_placement(id, sized).map_err(doc)?;
    }

    // Moving: everything on it goes along.
    let (cx, cy) = (placement.x, placement.y);
    let target = match (layout::point(spec, "x", "y")?, layout::point(spec, "dx", "dy")?) {
        (Some(at), _) => Some(at),
        (None, Some((dx, dy))) => Some((cx + dx, cy + dy)),
        (None, None) if (cx, cy) != (item.placement.x, item.placement.y) => Some((cx, cy)),
        (None, None) => None,
    };
    let moved = if let Some((x, y)) = target {
        let now = rect_of(board, &board.item(id).map_err(doc)?).center();
        let (dx, dy) = if matches!(item.kind, ItemKind::Group) { (x - now.0, y - now.1) } else { (x - item.placement.x, y - item.placement.y) };
        translate_tree(board, id, dx, dy)?;
        true
    } else {
        false
    };

    // Frames.
    if spec.has("frame") {
        if matches!(item.kind, ItemKind::Frame { .. }) {
            return Err(Failure::new(format!("{}: a frame cannot be put on another frame.", spec.path_of("frame"))));
        }
        if let Some(parent) = item.parent
            && board.item(parent).is_ok_and(|p| matches!(p.kind, ItemKind::Group))
        {
            return Err(Failure::new(format!(
                "{}: {id} is part of group {parent}; change the group's frame instead.",
                spec.path_of("frame")
            )));
        }
        match spec.str("frame")? {
            None => {
                board.reparent(id, None).map_err(doc)?;
                out.refiled = Some(None);
            }
            Some(name) => {
                let frame = items::item_id(name, &spec.path_of("frame"))?;
                let holder = board.item(frame).map_err(|_| items::no_item(frame, &spec.path_of("frame")))?;
                if !matches!(holder.kind, ItemKind::Frame { .. }) {
                    return Err(Failure::new(format!(
                        "{}: {frame} is {} item, not a frame.",
                        spec.path_of("frame"),
                        look::a_type(&holder.kind)
                    )));
                }
                let now = board.item(id).map_err(doc)?;
                let rect = seen_of(board, &now);
                let on_it = Rect::of(&holder.placement).inflate(0.5);
                let (px, py) = rect.center();
                let inside = px >= on_it.left && px <= on_it.right() && py >= on_it.top && py <= on_it.bottom();
                if !inside {
                    if moved {
                        return Err(Failure::new(format!(
                            "{}: ({}, {}) is outside frame {frame}, where Velm would hide it. Leave out x and y to \
                             place it on the frame, or give a point inside the frame.",
                            spec.path(),
                            geometry::round(px),
                            geometry::round(py)
                        )));
                    }
                    let spot = spot_on_frame(board, frame, (rect.width, rect.height), id)?;
                    out.grew = true;
                    translate_tree(board, id, spot.0 - px, spot.1 - py)?;
                }
                board.reparent(id, Some(frame)).map_err(doc)?;
                out.refiled = Some(Some(frame));
            }
        }
    } else if moved {
        out.refiled = refile(board, id)?;
    }

    match spec.choice("z", &["front", "back"])? {
        Some("front") => board.bring_to_front(id).map_err(doc)?,
        Some(_) => board.send_to_back(id).map_err(doc)?,
        None => {}
    }
    Ok(out)
}

/// One connector end while it is rebuilt: the item it is bound to, its anchor there (`None`: facing the other end),
/// and where it is in the world.
type EndState = (Option<ItemId>, Option<(f64, f64)>, (f64, f64));

/// A connector's ends, arrows, line and labels.
fn rebuild_connector(board: &Board, kind: &mut ItemKind, own: &mut Placement, spec: &Obj<'_>) -> Outcome<()> {
    let ItemKind::Connector { start, end, routing, dash, thickness, captions, .. } = kind else { return Ok(()) };
    if let Some(name) = spec.choice("start_arrow", ARROWS)? {
        start.arrowhead = items::arrow_of(name);
    }
    if let Some(name) = spec.choice("end_arrow", ARROWS)? {
        end.arrowhead = items::arrow_of(name);
    }
    if let Some(name) = spec.choice("routing", ROUTINGS)? {
        *routing = vellum_doc::Routing::from_tag(name).unwrap_or_default();
    }
    if let Some(name) = spec.choice("dash", DASHES)? {
        *dash = vellum_doc::Dash::from_tag(name).unwrap_or_default();
    }
    if let Some(width) = spec.num_in("thickness", 0.5, 50.0)? {
        *thickness = width;
    }
    if let Some(list) = items::captions(spec)? {
        *captions = list;
    }
    let moves = ["from", "to", "from_anchor", "to_anchor"].iter().any(|k| spec.has(k));
    if !moves {
        return Ok(());
    }
    // Each end as it is now, in the world; then the changed ends.
    let old_own = *own;
    let world = |end: &ConnectorEnd| geometry::end_point(board, &old_own, end);
    let bound = |end: &ConnectorEnd| end.target.filter(|t| board.contains(*t));
    let mut ends: Vec<EndState> =
        [&*start, &*end].iter().map(|e| (bound(e), bound(e).map(|_| e.anchor), world(e))).collect();
    for (slot, (key, anchor_key)) in [("from", "from_anchor"), ("to", "to_anchor")].into_iter().enumerate() {
        match items::end_at(spec, key)? {
            Some(EndAt::Item(Target::Id(id))) => {
                let item = board.item(id).map_err(|_| items::no_item(id, &spec.path_of(key)))?;
                if matches!(item.kind, ItemKind::Connector { .. } | ItemKind::Group) {
                    return Err(Failure::new(format!(
                        "{}: a connector cannot end on {} item.",
                        spec.path_of(key),
                        look::a_type(&item.kind)
                    )));
                }
                ends[slot] = (Some(id), None, (item.placement.x, item.placement.y));
            }
            Some(EndAt::Item(Target::Ref(name))) => {
                return Err(Failure::new(format!(
                    "{}: \"{name}\" is not an item id. Item ids look like \"42@7\".",
                    spec.path_of(key)
                )));
            }
            Some(EndAt::Point(x, y)) => ends[slot] = (None, None, (x, y)),
            None => {}
        }
        if let Some(anchor) = items::anchor(spec, anchor_key)? {
            if ends[slot].0.is_none() {
                return Err(Failure::new(format!(
                    "{}: only an end on an item has an anchor.",
                    spec.path_of(anchor_key)
                )));
            }
            ends[slot].1 = anchor;
        }
    }
    if let (Some(a), Some(b)) = (ends[0].0, ends[1].0)
        && a == b
    {
        return Err(Failure::new(format!("{}: a connector needs two different items.", spec.path())));
    }
    // Bound ends resolve on their items; a missing anchor faces the other end.
    let placement_of = |id: ItemId| board.item(id).map(|i| i.placement).ok();
    let centre = |slot: usize| match ends[slot].0.and_then(placement_of) {
        Some(p) => (p.x, p.y),
        None => ends[slot].2,
    };
    let mut points = [(0.0, 0.0); 2];
    let mut anchors = [(0.5, 0.5); 2];
    for slot in 0..2 {
        match ends[slot].0.and_then(placement_of) {
            Some(p) => {
                let anchor = ends[slot].1.unwrap_or_else(|| geometry::facing_anchor(&p, centre(1 - slot)));
                anchors[slot] = anchor;
                points[slot] = geometry::anchor_point(&p, anchor);
            }
            None => points[slot] = ends[slot].2,
        }
    }
    let new_own = geometry::connector_placement(points[0], points[1]);
    for (slot, side) in [&mut *start, &mut *end].into_iter().enumerate() {
        let arrow = side.arrowhead;
        *side = match ends[slot].0 {
            Some(id) => ConnectorEnd::bound(id, anchors[slot]),
            None => ConnectorEnd::free(geometry::free_anchor(&new_own, points[slot])),
        }
        .with_arrowhead(arrow);
    }
    *own = new_own;
    Ok(())
}

/// What `velm_delete_items` did.
#[derive(Debug, Default)]
pub struct Deleted {
    pub asked: Vec<ItemId>,
    pub connectors: Vec<ItemId>,
    pub locked: Vec<ItemId>,
    pub missing: Vec<String>,
    pub removed: usize,
}

/// Deletes items as the app does: locked ones are left, a frame or group takes what is on it. With `connectors`, a
/// connector bound to anything deleted goes too (the app leaves it hanging where it was).
pub fn delete(board: &mut Board, ids: &[ItemId], connectors: bool) -> Outcome<Deleted> {
    let mut out = Deleted::default();
    let mut doomed: Vec<ItemId> = Vec::new();
    for id in ids {
        match board.item(*id) {
            Err(_) => out.missing.push(id.to_string()),
            Ok(item) if item.style.locked => out.locked.push(*id),
            Ok(_) => {
                if !doomed.contains(id) {
                    doomed.push(*id);
                }
            }
        }
    }
    let mut gone: HashSet<ItemId> = HashSet::new();
    for id in &doomed {
        gone.insert(*id);
        gone.extend(board.descendants(*id));
    }
    if connectors {
        for item in board.items().unwrap_or_default() {
            if gone.contains(&item.id) || item.style.locked {
                continue;
            }
            if let ItemKind::Connector { start, end, .. } = &item.kind
                && [start.target, end.target].into_iter().flatten().any(|t| gone.contains(&t))
            {
                out.connectors.push(item.id);
            }
        }
    }
    let before = board.item_count();
    for id in doomed.iter().chain(out.connectors.iter()) {
        // A frame takes what is on it, so an id later in the list may be gone already.
        if board.contains(*id) {
            board.remove(*id).map_err(doc)?;
        }
    }
    out.asked = doomed;
    out.removed = before.saturating_sub(board.item_count());
    Ok(out)
}

/// Lays items out in a grid, row, column or flow. With `frame`, on that frame (which grows to hold them).
pub fn arrange(board: &mut Board, ids: &[ItemId], arrangement: &Arrangement, frame: Option<ItemId>) -> Outcome<Vec<(ItemId, Option<Option<ItemId>>)>> {
    let mut rects = Vec::with_capacity(ids.len());
    let mut centred = true;
    for (i, id) in ids.iter().enumerate() {
        let path = format!("items[{i}]");
        let item = board.item(*id).map_err(|_| items::no_item(*id, &path))?;
        if matches!(item.kind, ItemKind::Connector { .. }) {
            return Err(Failure::new(format!("{path}: {id} is a connector, which follows the items it joins; arrange those instead.")));
        }
        if item.style.locked {
            return Err(Failure::new(format!("{path}: {id} is locked. Unlock it with velm_update_items first if the user asked for this.")));
        }
        if Some(*id) == frame {
            return Err(Failure::new(format!("{path}: {id} is the frame the items are arranged on.")));
        }
        if frame.is_some() && matches!(item.kind, ItemKind::Frame { .. }) {
            return Err(Failure::new(format!("{path}: a frame cannot be put on another frame.")));
        }
        centred &= items::stands_centred(&item.kind);
        rects.push(seen_of(board, &item));
    }
    let mut seen = HashSet::new();
    for (i, id) in ids.iter().enumerate() {
        if !seen.insert(*id) {
            return Err(Failure::new(format!("items[{i}] repeats {id}.")));
        }
    }
    // Nothing inside another item of the list: it moves with that one already.
    for (i, id) in ids.iter().enumerate() {
        for other in ids {
            if other != id && board.descendants(*other).contains(id) {
                return Err(Failure::new(format!("items[{i}]: {id} is on {other}, which is in the list too and takes it along.")));
            }
        }
    }
    let sizes: Vec<(f64, f64)> = rects.iter().map(|r| (r.width, r.height)).collect();
    let (origin, kind) = match frame {
        Some(frame) => {
            let holder = board.item(frame).map_err(|_| items::no_item(frame, "frame"))?;
            if !matches!(holder.kind, ItemKind::Frame { .. }) {
                return Err(Failure::new(format!("frame: {frame} is {} item, not a frame.", look::a_type(&holder.kind))));
            }
            let r = Rect::of(&holder.placement);
            let kind = match arrangement.kind {
                Kind::Grid { columns: None } if arrangement.origin.is_none() => Kind::Flow { width: (r.width - 2.0 * FRAME_PADDING).max(1.0) },
                other => other,
            };
            (arrangement.origin.unwrap_or((r.left + FRAME_PADDING, r.top + FRAME_PADDING)), kind)
        }
        None => {
            let all = rects.iter().copied().reduce(Rect::union).unwrap_or(Rect { left: 0.0, top: 0.0, width: 0.0, height: 0.0 });
            (arrangement.origin.unwrap_or((all.left, all.top)), arrangement.kind)
        }
    };
    let mut centres = layout::place(&sizes, kind, arrangement.gap, origin);
    if centred {
        layout::centred(&sizes, kind, &mut centres);
    }
    let mut needed: Option<Rect> = None;
    for (i, id) in ids.iter().enumerate() {
        let (cx, cy) = rects[i].center();
        translate_tree(board, *id, centres[i].0 - cx, centres[i].1 - cy)?;
        let r = Rect::from_center(centres[i].0, centres[i].1, sizes[i].0, sizes[i].1);
        needed = Some(needed.map_or(r, |n| n.union(r)));
    }
    let mut out = Vec::with_capacity(ids.len());
    match frame {
        Some(frame) => {
            if let Some(needed) = needed {
                let rect = Rect::of(&board.item(frame).map_err(doc)?.placement);
                let wanted = rect.union(needed.inflate(FRAME_PADDING));
                if wanted != rect {
                    grow_to(board, frame, wanted)?;
                }
            }
            for id in ids {
                let item = board.item(*id).map_err(doc)?;
                if let Some(parent) = item.parent
                    && board.item(parent).is_ok_and(|p| matches!(p.kind, ItemKind::Group))
                {
                    out.push((*id, None));
                    continue;
                }
                if item.parent != Some(frame) {
                    board.reparent(*id, Some(frame)).map_err(doc)?;
                    out.push((*id, Some(Some(frame))));
                } else {
                    out.push((*id, None));
                }
            }
        }
        None => {
            for id in ids {
                out.push((*id, refile(board, *id)?));
            }
        }
    }
    Ok(out)
}

/// The answer's note on where an item was filed.
pub fn filed(refiled: Option<Option<ItemId>>) -> Option<Value> {
    refiled.map(|frame| match frame {
        Some(frame) => json!(frame.to_string()),
        None => Value::Null,
    })
}

/// The changes that replace an image's picture (`url`, `path`, `data` or `asset_id` on an image item): change index,
/// source and the field's path. A change to any other kind is left for [`apply`] to judge. Nothing is loaded here, so
/// the board is not held while a picture downloads.
pub fn picture_sources(board: &Board, changes: &[Change<'_>]) -> Outcome<Vec<(usize, Source, String)>> {
    let mut out = Vec::new();
    for (i, change) in changes.iter().enumerate() {
        let Ok(item) = board.item(change.id) else { continue };
        if !matches!(item.kind, ItemKind::Image { .. }) {
            continue;
        }
        if let Some(source) = images::source(&change.spec)? {
            let field = match source {
                Source::Path(_) => "path",
                Source::Data(_) => "data",
                Source::Asset(_) => "asset_id",
                Source::Url(_) => "url",
            };
            out.push((i, source, change.spec.path_of(field)));
        }
    }
    Ok(out)
}

/// Whether a change names a picture source at all (so its target's kind must be looked at before the edit).
pub fn names_a_picture(change: &Change<'_>) -> bool {
    images::SOURCE_FIELDS.iter().any(|field| change.spec.has(field))
}
