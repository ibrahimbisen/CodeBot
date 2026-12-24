//! New items. A spec is read into a [`Draft`] with every field checked before the board is touched; then
//! [`plan`] decides every placement and frame against the current board, and [`create`] writes them. A failure at
//! any step leaves the board as it was (the caller drops its copy), so one call adds all of its items or none.
//!
//! Velm's rules, followed here (`vellum-app/src/actions.rs`, `vellum-web/src/tools.rs`):
//! - `x, y` is an item's centre; sizes default to the app's own (`default_size`), a picture to its natural size.
//! - A frame's contents are its tree children, at absolute positions. An item whose centre lies on a frame belongs
//!   to the innermost such frame; a frame never belongs to another frame (`ActiveState::reframe`).
//! - A connector drawn between two items is bound to both, by the edge midpoints that face each other
//!   (`facing_anchor`), and ends in a filled arrow, straight, solid, 2 thick.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};
use vellum_doc::{
    ArrowKind, Board, CardMode, ConnectorCaption, ConnectorEnd, Dash, ItemId, ItemKind, NewItem, Placement, Routing,
    Style, StyledText,
};

use crate::answer::{Failure, Outcome};
use crate::args::{Obj, index_path};
use crate::geometry::{self, Rect};
use crate::images::{self, Picture, Source};
use crate::layout::{self, Arrangement, Kind};
use crate::look::{self, Look};
use crate::markdown;
use crate::measure;
use crate::shapes;
use crate::widgets::{chart, kanban, mindmap, table};

pub const TYPES: &[&str] =
    &["sticky", "text", "shape", "frame", "connector", "table", "chart", "kanban", "mindmap", "image", "link"];
pub const MAX_ITEMS: usize = 200;
pub const MAX_TEXT: usize = 20_000;
pub const ARROWS: &[&str] =
    &["none", "arrow", "open_arrow", "line", "circle", "filled_circle", "diamond", "filled_diamond"];
pub const ROUTINGS: &[&str] = &["straight", "curved", "orthogonal"];
pub const DASHES: &[&str] = &["solid", "dashed", "dotted"];
/// The space kept between a frame's edge and what is placed on it.
pub const FRAME_PADDING: f64 = 40.0;
/// The gap left between existing content and new items placed beside it.
const BESIDE: f64 = 120.0;
const LINK_WIDTH: f64 = 320.0;
const BANNER: f64 = 1200.0 / 630.0;
pub const TEXT_WORDS: f64 = 18.0;
const HEADING_WORDS: [f64; 3] = [48.0, 36.0, 24.0];
const SHAPE_WIDTHS: [f64; 5] = [200.0, 240.0, 320.0, 400.0, 480.0];
const SHAPE_WORDS: f64 = 14.0;
const SHAPE_MARGIN: f64 = 24.0;
/// `CONNECTOR_THICKNESS` in both front ends.
pub const CONNECTOR_THICKNESS: f64 = 2.0;
const MAX_COORD: f64 = 1e7;
const MAX_SIZE: f64 = 100_000.0;

const PLACED: &[&str] = &["type", "ref", "x", "y", "width", "height", "rotation", "frame"];
const CONNECTOR: &[&str] = &[
    "type",
    "ref",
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
    "color",
    "opacity",
    "locked",
];

/// An item named by its id on the board, or by the `ref` of an item made in the same call.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    Id(ItemId),
    Ref(String),
}

pub fn valid_ref(text: &str) -> bool {
    !text.is_empty() && text.len() <= 64 && text.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
}

pub fn target(text: &str, path: &str) -> Outcome<Target> {
    let text = text.trim();
    if let Ok(id) = text.parse::<ItemId>() {
        return Ok(Target::Id(id));
    }
    if valid_ref(text) {
        return Ok(Target::Ref(text.to_owned()));
    }
    Err(Failure::new(format!("{path} must be an item id (like \"42@7\") or the ref of an item made in this call.")))
}

pub fn item_id(text: &str, path: &str) -> Outcome<ItemId> {
    text.trim().parse::<ItemId>().map_err(|_| {
        Failure::new(format!("{path} must be an item id like \"42@7\", as velm_read_board reports it."))
    })
}

/// One end of a connector.
#[derive(Debug, Clone, PartialEq)]
pub enum EndAt {
    Item(Target),
    Point(f64, f64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct End {
    pub at: EndAt,
    /// `None`: the edge midpoint that faces the other end.
    pub anchor: Option<(f64, f64)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConnectorDraft {
    pub start: End,
    pub end: End,
    pub start_arrow: ArrowKind,
    pub end_arrow: ArrowKind,
    pub routing: Routing,
    pub dash: Dash,
    pub thickness: f64,
    pub captions: Vec<ConnectorCaption>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    /// Ready to add: sticky, text, shape, table, chart, kanban, mind map, link.
    Item(ItemKind),
    Frame { title: StyledText, contains: Vec<(String, Target)> },
    Connector(Box<ConnectorDraft>),
    Image(Source),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub path: String,
    pub reference: Option<String>,
    pub body: Body,
    pub at: Option<(f64, f64)>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub rotation: Option<f64>,
    pub frame: Option<Target>,
    pub look: Look,
}

impl Draft {
    pub fn type_name(&self) -> &'static str {
        match &self.body {
            Body::Item(kind) => look::type_name(kind),
            Body::Frame { .. } => "frame",
            Body::Connector(_) => "connector",
            Body::Image(_) => "image",
        }
    }

    fn contains_frame(&self) -> bool {
        matches!(&self.body, Body::Frame { contains, .. } if !contains.is_empty())
    }
}

pub fn arrow_of(name: &str) -> ArrowKind {
    match name {
        "arrow" => ArrowKind::FilledTriangle,
        "open_arrow" => ArrowKind::OpenTriangle,
        "line" => ArrowKind::LineArrow,
        "circle" => ArrowKind::Circle,
        "filled_circle" => ArrowKind::FilledCircle,
        "diamond" => ArrowKind::Diamond,
        "filled_diamond" => ArrowKind::FilledDiamond,
        _ => ArrowKind::None,
    }
}

pub fn arrow_name(arrow: ArrowKind) -> &'static str {
    match arrow {
        ArrowKind::None => "none",
        ArrowKind::FilledTriangle => "arrow",
        ArrowKind::OpenTriangle => "open_arrow",
        ArrowKind::LineArrow => "line",
        ArrowKind::Circle => "circle",
        ArrowKind::FilledCircle => "filled_circle",
        ArrowKind::Diamond => "diamond",
        ArrowKind::FilledDiamond => "filled_diamond",
    }
}

/// Markdown text, at most [`MAX_TEXT`] characters.
pub fn styled(spec: &Obj<'_>, key: &str) -> Outcome<Option<StyledText>> {
    Ok(spec.text(key, MAX_TEXT, false)?.map(markdown::parse))
}

/// An anchor: a name (`auto`, `top`, `right`, `bottom`, `left`, `center`) or `[fx, fy]` fractions of the box.
pub fn anchor(spec: &Obj<'_>, key: &str) -> Outcome<Option<Option<(f64, f64)>>> {
    match spec.get(key) {
        None => Ok(None),
        Some(Value::String(name)) => {
            let name = name.trim().to_ascii_lowercase();
            if !geometry::ANCHOR_NAMES.contains(&name.as_str()) {
                return Err(Failure::new(format!(
                    "{} must be one of {}, or [x, y] fractions of the item's box.",
                    spec.path_of(key),
                    geometry::ANCHOR_NAMES.join(", ")
                )));
            }
            Ok(Some(geometry::anchor_of(&name)))
        }
        Some(Value::Array(pair)) if pair.len() == 2 => {
            let fraction = |v: &Value| v.as_f64().filter(|f| (0.0..=1.0).contains(f));
            match (fraction(&pair[0]), fraction(&pair[1])) {
                (Some(x), Some(y)) => Ok(Some(Some((x, y)))),
                _ => Err(Failure::new(format!("{} must be two fractions from 0 to 1.", spec.path_of(key)))),
            }
        }
        Some(_) => Err(Failure::new(format!(
            "{} must be one of {}, or [x, y] fractions of the item's box.",
            spec.path_of(key),
            geometry::ANCHOR_NAMES.join(", ")
        ))),
    }
}

/// A connector end: an item id or ref, or `{x, y}` on the board.
pub fn end_at(spec: &Obj<'_>, key: &str) -> Outcome<Option<EndAt>> {
    match spec.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(EndAt::Item(target(text, &spec.path_of(key))?))),
        Some(value @ Value::Object(_)) => {
            let point = Obj::at(value, spec.path_of(key))?;
            point.allow(&["x", "y"])?;
            match layout::point(&point, "x", "y")? {
                Some((x, y)) => Ok(Some(EndAt::Point(x, y))),
                None => Err(Failure::new(format!("{} needs x and y.", spec.path_of(key)))),
            }
        }
        Some(_) => Err(Failure::new(format!(
            "{} must be an item id or ref, or {{\"x\": …, \"y\": …}} on the board.",
            spec.path_of(key)
        ))),
    }
}

/// `label` (one caption, in the middle) or `labels` (`[{text, position}]`, position 0 at the start to 1 at the end).
pub fn captions(spec: &Obj<'_>) -> Outcome<Option<Vec<ConnectorCaption>>> {
    if spec.has("label") && spec.has("labels") {
        return Err(Failure::new(format!("{}: give label or labels, not both.", spec.path())));
    }
    if spec.raw("label").is_some_and(Value::is_null) || spec.raw("labels").is_some_and(Value::is_null) {
        return Ok(Some(Vec::new()));
    }
    if let Some(text) = styled(spec, "label")? {
        return Ok(Some(if text.to_plain().is_empty() { Vec::new() } else { vec![ConnectorCaption::new(text)] }));
    }
    let Some(list) = spec.arr_len("labels", 0, 10)? else { return Ok(None) };
    let mut out = Vec::with_capacity(list.len());
    for (i, entry) in list.iter().enumerate() {
        let entry = Obj::at(entry, index_path(spec.path(), "labels", i))?;
        entry.allow(&["text", "position"])?;
        let text = markdown::parse(entry.req_text("text", 2000)?);
        let position = entry.num_in("position", 0.0, 1.0)?.unwrap_or(0.5);
        out.push(ConnectorCaption::at(text, position));
    }
    Ok(Some(out))
}

fn connector(spec: &Obj<'_>) -> Outcome<ConnectorDraft> {
    let required = |key: &str| {
        end_at(spec, key)?.ok_or_else(|| {
            Failure::new(format!("{} is required: an item id or ref, or {{\"x\": …, \"y\": …}}.", spec.path_of(key)))
        })
    };
    let start = End { at: required("from")?, anchor: anchor(spec, "from_anchor")?.flatten() };
    let end = End { at: required("to")?, anchor: anchor(spec, "to_anchor")?.flatten() };
    if let (EndAt::Item(a), EndAt::Item(b)) = (&start.at, &end.at)
        && a == b
    {
        return Err(Failure::new(format!("{}: a connector needs two different items.", spec.path())));
    }
    Ok(ConnectorDraft {
        start,
        end,
        start_arrow: arrow_of(spec.choice("start_arrow", ARROWS)?.unwrap_or("none")),
        end_arrow: arrow_of(spec.choice("end_arrow", ARROWS)?.unwrap_or("arrow")),
        routing: spec.choice("routing", ROUTINGS)?.and_then(Routing::from_tag).unwrap_or_default(),
        dash: spec.choice("dash", DASHES)?.and_then(Dash::from_tag).unwrap_or_default(),
        thickness: spec.num_in("thickness", 0.5, 50.0)?.unwrap_or(CONNECTOR_THICKNESS),
        captions: captions(spec)?.unwrap_or_default(),
    })
}

/// The link a card shows: an http or https address.
pub fn link_url(spec: &Obj<'_>) -> Outcome<Option<String>> {
    let Some(url) = spec.text("url", 8192, true)? else { return Ok(None) };
    let lower = url.trim().to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err(Failure::new(format!("{} must be an http or https address.", spec.path_of("url"))));
    }
    Ok(Some(url.trim().to_owned()))
}

/// Reads one `items[i]` of `velm_add_items`.
pub fn read(spec: &Obj<'_>) -> Outcome<Draft> {
    let kind = spec.choice("type", TYPES)?.ok_or_else(|| {
        Failure::new(format!("{} is required: one of {}.", spec.path_of("type"), TYPES.join(", ")))
    })?;
    let mut allowed: Vec<&str> = if kind == "connector" { CONNECTOR.to_vec() } else { PLACED.to_vec() };
    if kind != "connector" {
        allowed.extend_from_slice(look::FIELDS);
    }
    allowed.extend_from_slice(match kind {
        "sticky" | "text" => &["text"],
        "shape" => &["shape", "text"],
        "frame" => &["title", "contains"],
        "table" => table::ADD_FIELDS,
        "chart" => chart::FIELDS,
        "kanban" => kanban::ADD_FIELDS,
        "mindmap" => mindmap::ADD_FIELDS,
        "image" => images::SOURCE_FIELDS,
        "link" => &["url", "title", "description"],
        _ => &[],
    });
    spec.allow(&allowed)?;

    let reference = match spec.str("ref")? {
        Some(name) if valid_ref(name.trim()) => Some(name.trim().to_owned()),
        Some(_) => {
            return Err(Failure::new(format!(
                "{} must be 1 to 64 letters, digits, _, -, . or : (no @), so it cannot be mistaken for an item id.",
                spec.path_of("ref")
            )));
        }
        None => None,
    };
    let text = |key: &str| -> Outcome<StyledText> { Ok(styled(spec, key)?.unwrap_or_default()) };
    let body = match kind {
        "sticky" => Body::Item(ItemKind::Sticky { text: text("text")?, background: None }),
        "text" => {
            let words = text("text")?;
            if words.to_plain().trim().is_empty() {
                return Err(Failure::new(format!(
                    "{} is required: a text item with no words draws nothing.",
                    spec.path_of("text")
                )));
            }
            Body::Item(ItemKind::Text { text: words })
        }
        "shape" => {
            let shape = match spec.str("shape")? {
                Some(name) => shapes::from_name(name).ok_or_else(|| {
                    Failure::new(format!("{} must be one of {}.", spec.path_of("shape"), shapes::NAMES.join(", ")))
                })?,
                None => vellum_shapes::Shape::Rectangle,
            };
            Body::Item(ItemKind::Shape { form: shapes::encode(&shape), text: text("text")? })
        }
        "frame" => {
            let mut contains = Vec::new();
            if let Some(list) = spec.strings("contains", 1, 1000)? {
                for (i, name) in list.into_iter().enumerate() {
                    let path = format!("{}[{i}]", spec.path_of("contains"));
                    contains.push((path.clone(), target(name, &path)?));
                }
            }
            let title = styled(spec, "title")?.unwrap_or_else(|| StyledText::plain("Frame"));
            Body::Frame { title, contains }
        }
        "connector" => Body::Connector(Box::new(connector(spec)?)),
        "table" => Body::Item(ItemKind::Table { model: table::encode(&table::build(spec)?) }),
        "chart" => Body::Item(ItemKind::Chart { spec: chart::encode(&chart::build(spec)?) }),
        "kanban" => Body::Item(ItemKind::Kanban { board: kanban::encode(&kanban::build(spec)?) }),
        "mindmap" => Body::Item(ItemKind::MindMap { model: mindmap::encode(&mindmap::build(spec)?) }),
        "image" => Body::Image(images::source(spec)?.ok_or_else(|| {
            Failure::new(format!("{} needs one of url, path, data or asset_id.", spec.path()))
        })?),
        _ => {
            let url = link_url(spec)?.ok_or_else(|| Failure::new(format!("{} is required.", spec.path_of("url"))))?;
            Body::Item(ItemKind::LinkPreview {
                title: spec.text("title", 1000, false)?.map(str::to_owned),
                provider: vellum_link::provider_for(&url),
                url: Some(url),
                description: spec.text("description", 4000, false)?.map(str::to_owned),
                thumbnail: None,
                favicon: None,
                mode: CardMode::default(),
            })
        }
    };
    let frame = spec.str("frame")?.map(|name| target(name, &spec.path_of("frame"))).transpose()?;
    if frame.is_some() && matches!(body, Body::Frame { .. }) {
        return Err(Failure::new(format!("{}: a frame cannot be put on another frame.", spec.path_of("frame"))));
    }
    Ok(Draft {
        path: spec.path().to_owned(),
        reference,
        at: layout::point(spec, "x", "y")?,
        width: spec.num_in("width", 1.0, MAX_SIZE)?,
        height: spec.num_in("height", 1.0, MAX_SIZE)?,
        rotation: spec.num_in("rotation", -360.0, 360.0)?,
        frame,
        look: match kind {
            "connector" => connector_look(spec)?,
            "text" => text_look(spec)?,
            _ => look::read(spec, false)?,
        },
        body,
    })
}

fn connector_look(spec: &Obj<'_>) -> Outcome<Look> {
    let look = look::read(spec, false)?;
    Ok(Look { color: look.color, opacity: look.opacity, locked: look.locked, ..Look::default() })
}

fn text_look(spec: &Obj<'_>) -> Outcome<Look> {
    let look = look::read(spec, false)?;
    let words = spec.text("text", MAX_TEXT, false)?.and_then(heading_words).unwrap_or(TEXT_WORDS);
    Ok(Look { font_size: look.font_size.or(Some(Some(words))), ..look })
}

/// Reads `items` of `velm_add_items`: every spec, and that each `ref` is used once.
pub fn read_all(list: &[Value], key: &str) -> Outcome<Vec<Draft>> {
    let mut drafts = Vec::with_capacity(list.len());
    let mut seen = HashSet::new();
    for (i, value) in list.iter().enumerate() {
        let draft = read(&Obj::at(value, index_path("", key, i))?)?;
        if let Some(name) = &draft.reference
            && !seen.insert(name.clone())
        {
            return Err(Failure::new(format!("{}.ref \"{name}\" is used by an earlier item.", draft.path)));
        }
        drafts.push(draft);
    }
    Ok(drafts)
}

fn heading_words(markdown: &str) -> Option<f64> {
    let level = markdown::heading(markdown)?;
    HEADING_WORDS.get(level - 1).copied()
}

pub fn link_height(width: f64) -> f64 {
    let k = (width / LINK_WIDTH).max(0.875 * (width / 220.0).min(1.0));
    ((width - 16.0 * k) / BANNER + 104.84 * k).round()
}

fn shape_size(form: &str, text: &StyledText, size: f64, wide: Option<f64>) -> (f64, f64) {
    let room = shapes::room(&shapes::decode(form));
    let high = |width: f64| {
        let words = measure::styled(text, size, Some((width * room.across - SHAPE_MARGIN).max(size))).1;
        ((words + SHAPE_MARGIN) / room.down).max(width * room.lowest).round()
    };
    let width = wide.unwrap_or_else(|| {
        let [.., widest] = SHAPE_WIDTHS;
        SHAPE_WIDTHS.into_iter().find(|width| high(*width) <= *width).unwrap_or(widest)
    });
    (width, high(width))
}

/// The size an item is made at when the spec gives none (`ActiveState::default_size`, or the content's own).
fn natural_size(draft: &Draft, picture: Option<&Picture>) -> (f64, f64) {
    let wide = draft.width;
    let words = draft.look.font_size.flatten();
    match &draft.body {
        Body::Item(ItemKind::Sticky { .. }) => (199.0, 228.0),
        Body::Item(ItemKind::Text { text }) => measure::text_box(text, words.unwrap_or(TEXT_WORDS), wide),
        Body::Item(ItemKind::Shape { form, text }) => shape_size(form, text, words.unwrap_or(SHAPE_WORDS), wide),
        Body::Item(ItemKind::Table { model }) => {
            table::decode(model).map_or((480.0, 144.0), |t| table::natural_size(&t, wide))
        }
        Body::Item(ItemKind::Chart { .. }) => (480.0, 320.0),
        Body::Item(ItemKind::Kanban { board }) => {
            kanban::decode(board).map_or((720.0, 295.0), |k| kanban::natural_size(&k, wide))
        }
        Body::Item(ItemKind::MindMap { model }) => {
            mindmap::decode(model).map_or((477.0, 197.0), |m| mindmap::natural(&m).size)
        }
        Body::Item(ItemKind::LinkPreview { .. }) => {
            let width = wide.unwrap_or(LINK_WIDTH);
            (width, link_height(width))
        }
        Body::Item(_) => (200.0, 200.0),
        Body::Frame { .. } => (1600.0, 900.0),
        Body::Image(_) => picture.map_or((480.0, 360.0), |p| p.fitted),
        Body::Connector(_) => (1.0, 1.0),
    }
}

fn keeps_its_shape(draft: &Draft) -> bool {
    matches!(draft.body, Body::Image(_) | Body::Item(ItemKind::MindMap { .. }))
}

fn size_of(draft: &Draft, picture: Option<&Picture>) -> (f64, f64) {
    let (w, h) = natural_size(draft, picture);
    match (draft.width, draft.height) {
        (Some(width), Some(height)) => (width, height),
        (Some(width), None) if keeps_its_shape(draft) => (width, width * h / w),
        (None, Some(height)) if keeps_its_shape(draft) => (height * w / h, height),
        (width, height) => (width.unwrap_or(w), height.unwrap_or(h)),
    }
}

fn seen_of(draft: &Draft, size: (f64, f64)) -> Rect {
    let whole = Rect::from_center(0.0, 0.0, size.0, size.1);
    let upright = draft.rotation.is_none_or(|rotation| rotation == 0.0);
    match &draft.body {
        Body::Item(ItemKind::Sticky { .. }) if upright => geometry::paper(whole),
        _ => whole,
    }
}

pub fn stands_centred(kind: &ItemKind) -> bool {
    matches!(kind, ItemKind::Sticky { .. } | ItemKind::Shape { .. })
}

fn side_by_side(group: &[(&Draft, (f64, f64))], kind: Kind, gap: f64, origin: (f64, f64)) -> Vec<(f64, f64)> {
    let seen: Vec<Rect> = group.iter().map(|(draft, size)| seen_of(draft, *size)).collect();
    let sizes: Vec<(f64, f64)> = seen.iter().map(|rect| (rect.width, rect.height)).collect();
    let mut centres = layout::place(&sizes, kind, gap, origin);
    if group.iter().all(|(draft, _)| matches!(&draft.body, Body::Item(kind) if stands_centred(kind))) {
        layout::centred(&sizes, kind, &mut centres);
    }
    centres.into_iter().zip(&seen).map(|((x, y), rect)| (x - rect.center().0, y - rect.center().1)).collect()
}

/// What [`create`] reports for each item.
#[derive(Debug, Clone)]
pub struct Made {
    pub id: ItemId,
    pub draft: usize,
}

/// The decisions [`plan`] makes, which [`create`] carries out.
#[derive(Debug, Default)]
pub struct Plan {
    /// Placement per draft (connectors: computed when made).
    placements: HashMap<usize, Placement>,
    /// The frame each draft goes on, by board id or by the draft that makes it.
    parents: HashMap<usize, Parent>,
    /// Existing frames that grow to hold what is placed on them.
    pub grown: Vec<(ItemId, Placement)>,
    /// Draft index per ref.
    refs: HashMap<String, usize>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Parent {
    Board(ItemId),
    Draft(usize),
}

/// A frame known to the plan: an existing one on the board or one this call makes.
#[derive(Debug, Clone, Copy)]
struct FrameBox {
    parent: Parent,
    placement: Placement,
}

fn frames_on(board: &Board) -> Vec<FrameBox> {
    board
        .items()
        .unwrap_or_default()
        .into_iter()
        .filter(|item| matches!(item.kind, ItemKind::Frame { .. }))
        .map(|item| FrameBox { parent: Parent::Board(item.id), placement: item.placement })
        .collect()
}

/// The innermost frame (smallest area) whose box holds a point: the app's rule for which frame an item is on.
fn home(frames: &[FrameBox], point: (f64, f64)) -> Option<Parent> {
    frames
        .iter()
        .filter(|f| {
            let r = Rect::from_center(f.placement.x, f.placement.y, f.placement.scaled_size().0, f.placement.scaled_size().1);
            point.0 >= r.left && point.0 <= r.right() && point.1 >= r.top && point.1 <= r.bottom()
        })
        .min_by(|a, b| {
            let area = |p: &Placement| p.scaled_size().0 * p.scaled_size().1;
            area(&a.placement).total_cmp(&area(&b.placement))
        })
        .map(|f| f.parent)
}

/// The frame of the app's rule for an item at `point` on the board, as a board id.
pub fn home_frame(board: &Board, point: (f64, f64), except: &[ItemId]) -> Option<ItemId> {
    let frames: Vec<FrameBox> =
        frames_on(board).into_iter().filter(|f| !matches!(f.parent, Parent::Board(id) if except.contains(&id))).collect();
    match home(&frames, point) {
        Some(Parent::Board(id)) => Some(id),
        _ => None,
    }
}

impl Plan {
    fn resolve_frame(&self, board: &Board, drafts: &[Draft], target: &Target, path: &str) -> Outcome<Parent> {
        match target {
            Target::Id(id) => {
                let item = board.item(*id).map_err(|_| no_item(*id, path))?;
                if !matches!(item.kind, ItemKind::Frame { .. }) {
                    return Err(Failure::new(format!("{path}: {id} is {} item, not a frame.", look::a_type(&item.kind))));
                }
                Ok(Parent::Board(*id))
            }
            Target::Ref(name) => {
                let index = *self.refs.get(name).ok_or_else(|| no_ref(name, path))?;
                match &drafts[index].body {
                    Body::Frame { contains, .. } if contains.is_empty() => Ok(Parent::Draft(index)),
                    Body::Frame { .. } => Err(Failure::new(format!(
                        "{path}: frame \"{name}\" is made around its contains list; list this item there instead."
                    ))),
                    _ => Err(Failure::new(format!("{path}: \"{name}\" is not a frame."))),
                }
            }
        }
    }

    fn frame_placement(&self, board: &Board, parent: Parent) -> Option<Placement> {
        match parent {
            Parent::Board(id) => {
                self.grown.iter().rev().find(|(g, _)| *g == id).map(|(_, p)| *p).or_else(|| board.item(id).ok().map(|i| i.placement))
            }
            Parent::Draft(index) => self.placements.get(&index).copied(),
        }
    }

    fn set_frame_placement(&mut self, parent: Parent, placement: Placement) {
        match parent {
            Parent::Board(id) => self.grown.push((id, placement)),
            Parent::Draft(index) => {
                self.placements.insert(index, placement);
            }
        }
    }
}

pub fn no_item(id: ItemId, path: &str) -> Failure {
    Failure::new(format!("{path}: there is no item {id} on this board. Call velm_read_board to see its items."))
}

fn no_ref(name: &str, path: &str) -> Failure {
    Failure::new(format!(
        "{path}: \"{name}\" is neither an item id nor the ref of an item made in this call. Item ids look like \"42@7\"."
    ))
}

fn placement(at: (f64, f64), size: (f64, f64), rotation: Option<f64>) -> Placement {
    Placement { rotation: rotation.unwrap_or(0.0), ..Placement::new(at.0, at.1, size.0, size.1) }
}

fn seen_at(draft: &Draft, placement: &Placement) -> Rect {
    match &draft.body {
        Body::Item(ItemKind::Sticky { .. }) if placement.rotation == 0.0 => geometry::paper(Rect::of(placement)),
        _ => Rect::of(placement),
    }
}

fn check_point(at: (f64, f64), path: &str) -> Outcome<()> {
    if at.0.abs() > MAX_COORD || at.1.abs() > MAX_COORD {
        return Err(Failure::new(format!("{path}: x and y must be within ±{MAX_COORD}.")));
    }
    Ok(())
}

/// Decides where every draft goes and which frame holds it, without changing the board.
pub fn plan(board: &Board, drafts: &[Draft], pictures: &HashMap<usize, Picture>, arrangement: &Arrangement) -> Outcome<Plan> {
    let mut plan = Plan::default();
    for (index, draft) in drafts.iter().enumerate() {
        if let Some(name) = &draft.reference {
            plan.refs.insert(name.clone(), index);
        }
    }
    // Every item and ref a draft names must exist, and be of a kind that can be named there.
    for draft in drafts {
        if let Body::Connector(connector) = &draft.body {
            for (end, key) in [(&connector.start, "from"), (&connector.end, "to")] {
                if let EndAt::Item(target) = &end.at {
                    let path = format!("{}.{key}", draft.path);
                    match target {
                        Target::Id(id) => {
                            let item = board.item(*id).map_err(|_| no_item(*id, &path))?;
                            if matches!(item.kind, ItemKind::Connector { .. } | ItemKind::Group) {
                                return Err(Failure::new(format!(
                                    "{path}: a connector cannot end on {} item.",
                                    look::a_type(&item.kind)
                                )));
                            }
                        }
                        Target::Ref(name) => {
                            let index = *plan.refs.get(name).ok_or_else(|| no_ref(name, &path))?;
                            if matches!(drafts[index].body, Body::Connector(_)) {
                                return Err(Failure::new(format!("{path}: a connector cannot end on another connector.")));
                            }
                        }
                    }
                }
            }
        }
        if let Body::Frame { contains, .. } = &draft.body {
            let mut seen = HashSet::new();
            for (path, target) in contains {
                if !seen.insert(target.clone()) {
                    return Err(Failure::new(format!("{path} names an item that is already in this list.")));
                }
                match target {
                    Target::Id(id) => {
                        let item = board.item(*id).map_err(|_| no_item(*id, path))?;
                        if matches!(item.kind, ItemKind::Frame { .. }) {
                            return Err(Failure::new(format!("{path}: a frame cannot be put on another frame.")));
                        }
                        if let Some(parent) = item.parent
                            && board.item(parent).is_ok_and(|p| matches!(p.kind, ItemKind::Group))
                        {
                            return Err(Failure::new(format!(
                                "{path}: {id} is part of group {parent}; name the group instead."
                            )));
                        }
                    }
                    Target::Ref(name) => {
                        let index = *plan.refs.get(name).ok_or_else(|| no_ref(name, path))?;
                        let other = &drafts[index];
                        if matches!(other.body, Body::Frame { .. } | Body::Connector(_)) {
                            return Err(Failure::new(format!("{path}: a frame holds items, not {}s.", other.type_name())));
                        }
                        if other.frame.is_some() {
                            return Err(Failure::new(format!(
                                "{path}: \"{name}\" already names a frame of its own."
                            )));
                        }
                    }
                }
            }
        }
    }

    let sizes: Vec<(f64, f64)> = drafts.iter().enumerate().map(|(i, d)| size_of(d, pictures.get(&i))).collect();
    let in_contains: HashSet<usize> = drafts
        .iter()
        .flat_map(|d| match &d.body {
            Body::Frame { contains, .. } => contains.iter().filter_map(|(_, t)| match t {
                Target::Ref(name) => plan.refs.get(name).copied(),
                Target::Id(_) => None,
            }).collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect();

    // 1. Items given a place keep it.
    for (index, draft) in drafts.iter().enumerate() {
        if matches!(draft.body, Body::Connector(_)) || draft.contains_frame() {
            continue;
        }
        if let Some(at) = draft.at {
            check_point(at, &draft.path)?;
            plan.placements.insert(index, placement(at, sizes[index], draft.rotation));
        }
    }

    // 2. Loose items with no place: side by side, right of everything on the board (or where `layout` says).
    let loose: Vec<usize> = (0..drafts.len())
        .filter(|&i| {
            let d = &drafts[i];
            d.at.is_none() && d.frame.is_none() && !matches!(d.body, Body::Connector(_)) && !d.contains_frame()
        })
        .collect();
    if !loose.is_empty() {
        let origin = match arrangement.origin {
            Some(origin) => origin,
            None => {
                let placed = plan.placements.values().map(Rect::of).reduce(Rect::union);
                let existing = geometry::seen_bounds(board, None);
                match existing.into_iter().chain(placed).reduce(Rect::union) {
                    Some(content) => (content.right() + BESIDE, content.top),
                    None => (0.0, 0.0),
                }
            }
        };
        let group: Vec<(&Draft, (f64, f64))> = loose.iter().map(|&i| (&drafts[i], sizes[i])).collect();
        for (slot, centre) in side_by_side(&group, arrangement.kind, arrangement.gap, origin).into_iter().enumerate() {
            let index = loose[slot];
            plan.placements.insert(index, placement(centre, sizes[index], drafts[index].rotation));
        }
    }

    // 3. Which frame each placed item is on: the one it names, else the app's rule for where its centre is.
    let mut frames = frames_on(board);
    for (index, draft) in drafts.iter().enumerate() {
        if matches!(draft.body, Body::Frame { .. })
            && !draft.contains_frame()
            && let Some(p) = plan.placements.get(&index)
        {
            frames.push(FrameBox { parent: Parent::Draft(index), placement: *p });
        }
    }
    for (index, draft) in drafts.iter().enumerate() {
        if matches!(draft.body, Body::Connector(_) | Body::Frame { .. }) || in_contains.contains(&index) {
            continue;
        }
        match &draft.frame {
            Some(target) => {
                let parent = plan.resolve_frame(board, drafts, target, &format!("{}.frame", draft.path))?;
                plan.parents.insert(index, parent);
            }
            None => {
                if let Some(p) = plan.placements.get(&index)
                    && let Some(parent) = home(&frames, (p.x, p.y))
                {
                    plan.parents.insert(index, parent);
                }
            }
        }
    }

    // 4. Items that name a frame and no place go on that frame, below what is already there; the frame grows to
    // hold them.
    let mut on_frame: Vec<(Parent, Vec<usize>)> = Vec::new();
    for (index, draft) in drafts.iter().enumerate() {
        if draft.at.is_some() || draft.frame.is_none() {
            continue;
        }
        let Some(parent) = plan.parents.get(&index).copied() else { continue };
        match on_frame.iter_mut().find(|(p, _)| *p == parent) {
            Some((_, list)) => list.push(index),
            None => on_frame.push((parent, vec![index])),
        }
    }
    for (parent, list) in on_frame {
        let frame = plan
            .frame_placement(board, parent)
            .ok_or_else(|| Failure::new(format!("{}.frame: the frame has no place yet.", drafts[list[0]].path)))?;
        let rect = Rect::of(&frame);
        let below = match parent {
            Parent::Board(id) => {
                let children: Vec<ItemId> = board
                    .children(Some(id))
                    .into_iter()
                    .filter(|c| board.item(*c).is_ok_and(|i| !matches!(i.kind, ItemKind::Connector { .. })))
                    .collect();
                geometry::seen_bounds(board, Some(&children)).map(|b| b.bottom())
            }
            Parent::Draft(_) => None,
        };
        let placed_here = plan
            .parents
            .iter()
            .filter(|(i, p)| **p == parent && drafts[**i].at.is_some())
            .filter_map(|(i, _)| plan.placements.get(i).map(|p| seen_at(&drafts[*i], p).bottom()))
            .fold(None, |acc: Option<f64>, b| Some(acc.map_or(b, |a| a.max(b))));
        let top = below.into_iter().chain(placed_here).fold(rect.top + FRAME_PADDING, |a, b| a.max(b + arrangement.gap));
        let origin = (rect.left + FRAME_PADDING, top);
        let width = (rect.width - 2.0 * FRAME_PADDING).max(1.0);
        let kind = match arrangement.kind {
            Kind::Grid { columns: None } => Kind::Flow { width },
            other => other,
        };
        let group: Vec<(&Draft, (f64, f64))> = list.iter().map(|&i| (&drafts[i], sizes[i])).collect();
        let centres = side_by_side(&group, kind, arrangement.gap, origin);
        let mut needed = rect;
        for (slot, centre) in centres.into_iter().enumerate() {
            let index = list[slot];
            let p = placement(centre, sizes[index], drafts[index].rotation);
            needed = needed.union(seen_at(&drafts[index], &p).inflate(FRAME_PADDING));
            plan.placements.insert(index, p);
        }
        if needed != rect {
            // Grown right and down only, so the frame's title and left edge stay where the person put them.
            let grown_rect = Rect { left: rect.left, top: rect.top, width: needed.right() - rect.left, height: needed.bottom() - rect.top };
            let (cx, cy) = grown_rect.center();
            let grown = Placement {
                x: cx,
                y: cy,
                width: grown_rect.width / frame.scale,
                height: grown_rect.height / frame.scale,
                ..frame
            };
            plan.set_frame_placement(parent, grown);
        }
    }

    // 5. An item given a place on a frame must be on it, or Velm hides it (`clipped_by_frame`).
    for (index, draft) in drafts.iter().enumerate() {
        let (Some(at), Some(parent)) = (draft.at, plan.parents.get(&index).copied()) else { continue };
        if draft.frame.is_none() {
            continue;
        }
        let frame = plan.frame_placement(board, parent).unwrap_or_default();
        if !Rect::of(&frame).inflate(0.5).contains_point(at) {
            return Err(Failure::new(format!(
                "{}: ({}, {}) is outside its frame, where Velm would hide it. Leave out x and y to place it on the \
                 frame, or give a point inside the frame.",
                draft.path,
                geometry::round(at.0),
                geometry::round(at.1)
            )));
        }
    }

    // 6. Frames made around a list of items.
    for (index, draft) in drafts.iter().enumerate() {
        let Body::Frame { contains, .. } = &draft.body else { continue };
        if contains.is_empty() {
            continue;
        }
        let mut content: Option<Rect> = None;
        for (path, target) in contains {
            let rect = match target {
                Target::Id(id) => geometry::seen_bounds(board, Some(&[*id])).ok_or_else(|| no_item(*id, path))?,
                Target::Ref(name) => {
                    let other = plan.refs[name];
                    seen_at(&drafts[other], plan.placements.get(&other).ok_or_else(|| no_ref(name, path))?)
                }
            };
            content = Some(content.map_or(rect, |c| c.union(rect)));
        }
        let content = content.unwrap_or(Rect { left: 0.0, top: 0.0, width: 1.0, height: 1.0 }).inflate(FRAME_PADDING * 1.5);
        let (w, h) = (draft.width.unwrap_or(content.width), draft.height.unwrap_or(content.height));
        let at = draft.at.unwrap_or_else(|| content.center());
        check_point(at, &draft.path)?;
        plan.placements.insert(index, placement(at, (w, h), draft.rotation));
    }
    Ok(plan)
}

trait Contains {
    fn contains_point(&self, point: (f64, f64)) -> bool;
}

impl Contains for Rect {
    fn contains_point(&self, point: (f64, f64)) -> bool {
        point.0 >= self.left && point.0 <= self.right() && point.1 >= self.top && point.1 <= self.bottom()
    }
}

/// Adds every draft as planned. Answers what was made, per draft, in the order given.
pub fn create(
    board: &mut Board,
    drafts: &[Draft],
    pictures: &HashMap<usize, Picture>,
    plan: &Plan,
) -> Outcome<Vec<Made>> {
    let doc = |e: vellum_doc::DocError| Failure::new(format!("Velm refused the change: {e}."));
    let mut ids: HashMap<usize, ItemId> = HashMap::new();
    let make = |board: &mut Board, index: usize, kind: ItemKind, parent: Option<ItemId>| -> Outcome<ItemId> {
        let draft = &drafts[index];
        let mut kind = kind;
        let mut style = Style::default();
        look::apply(&draft.look, &mut kind, &mut style, &draft.path)?;
        let placement = plan.placements.get(&index).copied().unwrap_or_default();
        board.add(NewItem::new(kind, placement).with_style(style).with_parent(parent)).map_err(doc)
    };

    // Frames first, so what goes on them has somewhere to go.
    for (index, draft) in drafts.iter().enumerate() {
        if let Body::Frame { title, contains } = &draft.body
            && contains.is_empty()
        {
            let kind = ItemKind::Frame { title: title.clone(), order: None, speaker_notes: None };
            ids.insert(index, make(board, index, kind, None)?);
        }
    }
    for (id, placement) in &plan.grown {
        board.set_placement(*id, *placement).map_err(doc)?;
    }
    let parent_of = |ids: &HashMap<usize, ItemId>, index: usize| -> Option<ItemId> {
        match plan.parents.get(&index)? {
            Parent::Board(id) => Some(*id),
            Parent::Draft(frame) => ids.get(frame).copied(),
        }
    };
    for (index, draft) in drafts.iter().enumerate() {
        let kind = match &draft.body {
            Body::Item(kind) => kind.clone(),
            Body::Image(_) => {
                let picture = pictures.get(&index).ok_or_else(|| Failure::new(format!("{}: the picture is missing.", draft.path)))?;
                ItemKind::Image { asset_id: picture.asset_id.clone(), crop: None }
            }
            Body::Frame { .. } | Body::Connector(_) => continue,
        };
        let parent = parent_of(&ids, index);
        ids.insert(index, make(board, index, kind, parent)?);
    }
    for (index, draft) in drafts.iter().enumerate() {
        let Body::Frame { title, contains } = &draft.body else { continue };
        if contains.is_empty() {
            continue;
        }
        let kind = ItemKind::Frame { title: title.clone(), order: None, speaker_notes: None };
        let frame = make(board, index, kind, None)?;
        for (path, target) in contains {
            let id = match target {
                Target::Id(id) => *id,
                Target::Ref(name) => *plan.refs.get(name).and_then(|i| ids.get(i)).ok_or_else(|| no_ref(name, path))?,
            };
            board.reparent(id, Some(frame)).map_err(doc)?;
        }
        // Frames are drawn behind what is on them; keep it behind the loose items too, as one drawn first would be.
        board.send_to_back(frame).map_err(doc)?;
        ids.insert(index, frame);
    }
    for (index, draft) in drafts.iter().enumerate() {
        let Body::Connector(connector) = &draft.body else { continue };
        let resolve = |end: &End, key: &str| -> Outcome<Option<(ItemId, Placement)>> {
            let EndAt::Item(target) = &end.at else { return Ok(None) };
            let path = format!("{}.{key}", draft.path);
            let id = match target {
                Target::Id(id) => *id,
                Target::Ref(name) => *plan.refs.get(name).and_then(|i| ids.get(i)).ok_or_else(|| no_ref(name, &path))?,
            };
            let item = board.item(id).map_err(|_| no_item(id, &path))?;
            Ok(Some((id, item.placement)))
        };
        let start = resolve(&connector.start, "from")?;
        let end = resolve(&connector.end, "to")?;
        let kind = connector_kind(connector, start, end);
        let (kind, own) = kind;
        let mut kind = kind;
        let mut style = Style::default();
        look::apply(&draft.look, &mut kind, &mut style, &draft.path)?;
        let id = board.add(NewItem::new(kind, own).with_style(style)).map_err(doc)?;
        ids.insert(index, id);
    }
    Ok((0..drafts.len()).filter_map(|i| ids.get(&i).map(|id| Made { id: *id, draft: i })).collect())
}

/// A connector between its two ends, bound where an end is an item (`vellum-web/src/tools.rs` `add_connector`).
pub fn connector_kind(
    draft: &ConnectorDraft,
    start: Option<(ItemId, Placement)>,
    end: Option<(ItemId, Placement)>,
) -> (ItemKind, Placement) {
    let centre_or = |bound: &Option<(ItemId, Placement)>, at: &EndAt| match (bound, at) {
        (Some((_, p)), _) => (p.x, p.y),
        (None, EndAt::Point(x, y)) => (*x, *y),
        (None, EndAt::Item(_)) => (0.0, 0.0),
    };
    let toward_start = centre_or(&start, &draft.start.at);
    let toward_end = centre_or(&end, &draft.end.at);
    // Where each end sits in the world, so the connector's own box spans the line.
    let world = |bound: &Option<(ItemId, Placement)>, end: &End, toward: (f64, f64)| match bound {
        Some((_, p)) => geometry::anchor_point(p, end.anchor.unwrap_or_else(|| geometry::facing_anchor(p, toward))),
        None => match end.at {
            EndAt::Point(x, y) => (x, y),
            EndAt::Item(_) => (0.0, 0.0),
        },
    };
    let a = world(&start, &draft.start, toward_end);
    let b = world(&end, &draft.end, toward_start);
    let own = geometry::connector_placement(a, b);
    let make_end = |bound: &Option<(ItemId, Placement)>, end: &End, toward: (f64, f64), point: (f64, f64)| match bound {
        Some((id, p)) => ConnectorEnd::bound(*id, end.anchor.unwrap_or_else(|| geometry::facing_anchor(p, toward))),
        None => ConnectorEnd::free(geometry::free_anchor(&own, point)),
    };
    let kind = ItemKind::Connector {
        start: make_end(&start, &draft.start, toward_end, a).with_arrowhead(draft.start_arrow),
        end: make_end(&end, &draft.end, toward_start, b).with_arrowhead(draft.end_arrow),
        routing: draft.routing,
        dash: draft.dash,
        thickness: draft.thickness,
        color: None,
        captions: draft.captions.clone(),
    };
    (kind, own)
}

/// One line of `velm_add_items`'s answer.
pub fn report(board: &Board, drafts: &[Draft], made: &[Made]) -> Vec<Value> {
    made.iter()
        .map(|m| {
            let draft = &drafts[m.draft];
            let mut out = Map::new();
            out.insert("index".into(), json!(m.draft));
            out.insert("id".into(), json!(m.id.to_string()));
            if let Some(name) = &draft.reference {
                out.insert("ref".into(), json!(name));
            }
            out.insert("type".into(), json!(draft.type_name()));
            if let Ok(item) = board.item(m.id) {
                if !matches!(item.kind, ItemKind::Connector { .. }) {
                    let (w, h) = item.placement.scaled_size();
                    out.insert("x".into(), json!(geometry::round(item.placement.x)));
                    out.insert("y".into(), json!(geometry::round(item.placement.y)));
                    out.insert("width".into(), json!(geometry::round(w)));
                    out.insert("height".into(), json!(geometry::round(h)));
                }
                if let Some(parent) = item.parent {
                    out.insert("frame".into(), json!(parent.to_string()));
                }
            }
            Value::Object(out)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drafts(items: Value) -> Vec<Draft> {
        read_all(items.as_array().unwrap(), "items").unwrap_or_else(|e| panic!("{}", e.message))
    }

    fn add(board: &mut Board, items: Value) -> Vec<Made> {
        let drafts = drafts(items);
        let plan = plan(board, &drafts, &HashMap::new(), &Arrangement::default()).unwrap_or_else(|e| panic!("{}", e.message));
        create(board, &drafts, &HashMap::new(), &plan).unwrap_or_else(|e| panic!("{}", e.message))
    }

    #[test]
    fn stickies_and_a_connector_between_them_by_ref() {
        let mut board = Board::new();
        let made = add(&mut board, json!([
            { "type": "sticky", "ref": "a", "text": "**One**", "color": "blue", "x": 0, "y": 0 },
            { "type": "sticky", "ref": "b", "text": "Two", "x": 400, "y": 0 },
            { "type": "connector", "from": "a", "to": "b", "label": "next" }
        ]));
        assert_eq!(made.len(), 3);
        let connector = board.item(made[2].id).unwrap();
        let ItemKind::Connector { start, end, captions, thickness, .. } = connector.kind else { panic!() };
        assert_eq!(start.target, Some(made[0].id));
        assert_eq!(start.anchor, ConnectorEnd::RIGHT);
        assert_eq!(end.target, Some(made[1].id));
        assert_eq!(end.anchor, ConnectorEnd::LEFT);
        assert_eq!(end.arrowhead, ArrowKind::FilledTriangle);
        assert_eq!(start.arrowhead, ArrowKind::None);
        assert_eq!(thickness, 2.0);
        assert_eq!(captions[0].text.to_plain(), "next");
        let sticky = board.item(made[0].id).unwrap();
        assert_eq!((sticky.placement.width, sticky.placement.height), (199.0, 228.0));
        assert!(matches!(sticky.kind, ItemKind::Sticky { background: Some(_), .. }));
    }

    #[test]
    fn items_without_a_place_go_right_of_the_content() {
        let mut board = Board::new();
        add(&mut board, json!([{ "type": "shape", "x": 0, "y": 0, "width": 100, "height": 100 }]));
        let made = add(&mut board, json!([{ "type": "sticky" }, { "type": "sticky" }]));
        let paper = |at: usize| geometry::paper(Rect::of(&board.item(made[at].id).unwrap().placement));
        let (first, second) = (paper(0), paper(1));
        assert!((first.left - (50.0 + BESIDE)).abs() < 1e-9, "{first:?}");
        assert!((first.top + 50.0).abs() < 1e-9, "{first:?}");
        assert!((second.left - first.right() - layout::DEFAULT_GAP).abs() < 1e-9, "{first:?} {second:?}");
    }

    #[test]
    fn an_item_on_a_frame_is_its_child_and_the_frame_grows_to_hold_it() {
        let mut board = Board::new();
        let made = add(&mut board, json!([
            { "type": "frame", "ref": "f", "title": "Plan", "x": 0, "y": 0, "width": 300, "height": 300 },
            { "type": "sticky", "frame": "f" },
            { "type": "sticky", "frame": "f" },
            { "type": "sticky", "x": 50, "y": 50 }
        ]));
        let frame = board.item(made[0].id).unwrap();
        for m in &made[1..] {
            assert_eq!(board.parent_of(m.id), Some(made[0].id), "{m:?}");
            let rect = Rect::of(&board.item(m.id).unwrap().placement);
            let f = Rect::of(&frame.placement);
            assert!(rect.left >= f.left && rect.right() <= f.right() && rect.bottom() <= f.bottom(), "{rect:?} {f:?}");
        }
        // Grown right and down only.
        assert!((frame.placement.x - frame.placement.width / 2.0 + 150.0).abs() < 1e-9);
    }

    #[test]
    fn a_frame_around_items_adopts_them() {
        let mut board = Board::new();
        let made = add(&mut board, json!([
            { "type": "sticky", "ref": "a", "x": 0, "y": 0 },
            { "type": "sticky", "ref": "b", "x": 300, "y": 0 },
            { "type": "frame", "title": "Both", "contains": ["a", "b"] }
        ]));
        assert_eq!(board.parent_of(made[0].id), Some(made[2].id));
        assert_eq!(board.parent_of(made[1].id), Some(made[2].id));
        assert_eq!(board.children(None), vec![made[2].id]);
    }

    #[test]
    fn mistakes_are_refused_before_anything_is_made() {
        let board = Board::new();
        for (items, wanted) in [
            (json!([{ "type": "sticky", "frame": "nope" }]), "items[0].frame: \"nope\" is neither"),
            (json!([{ "type": "connector", "from": "1@2", "to": { "x": 0, "y": 0 } }]), "there is no item 1@2"),
            (json!([{ "type": "sticky", "ref": "a" }, { "type": "text", "ref": "a", "text": "x" }]), "used by an earlier item"),
            (json!([{ "type": "frame", "ref": "f", "x": 0, "y": 0, "width": 100, "height": 100 }, { "type": "sticky", "frame": "f", "x": 900, "y": 900 }]), "outside its frame"),
            (json!([{ "type": "text" }]), "a text item with no words"),
            (json!([{ "type": "sticky", "colour": "red" }]), "unknown field \"colour\""),
        ] {
            let error = match read_all(items.as_array().unwrap(), "items") {
                Err(e) => e.message,
                Ok(drafts) => plan(&board, &drafts, &HashMap::new(), &Arrangement::default()).unwrap_err().message,
            };
            assert!(error.contains(wanted), "{error}");
        }
    }

    #[test]
    fn a_text_item_is_sized_for_its_words() {
        let mut board = Board::new();
        let made = add(&mut board, json!([
            { "type": "text", "text": "Hi" },
            { "type": "text", "text": "word ".repeat(200) },
            { "type": "text", "text": "## Plan" }
        ]));
        let item = |at: usize| board.item(made[at].id).unwrap();
        let (short, long, title) = (item(0), item(1), item(2));
        assert!(short.placement.width < 30.0 && short.placement.height < 30.0, "{:?}", short.placement);
        assert_eq!(long.placement.width, 720.0);
        assert!(long.placement.height > 200.0);
        assert_eq!((short.style.font_size, title.style.font_size), (Some(TEXT_WORDS), Some(36.0)));
    }
}
