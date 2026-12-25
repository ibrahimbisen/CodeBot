//! An item's look: which stored field each tool field means for each kind, written and read the same way.
//!
//! `color` is the item's main colour, which Velm keeps in a different place per kind (`vellum-project/src/export.rs`
//! `convert`): a sticky's colour is its kind's `background`, a connector's and an ink stroke's is the kind's `color`,
//! a text item's is its text colour, and a shape's, frame's or widget's is the style's `fill`.

use serde_json::{Map, Value, json};
use vellum_doc::{Align, Color, ItemKind, Style};

use crate::answer::{Failure, Outcome};
use crate::args::Obj;
use crate::color;

pub const FIELDS: &[&str] =
    &["color", "text_color", "border_color", "border_width", "font_size", "align", "opacity", "locked"];
pub const ALIGNS: &[&str] = &["left", "center", "right"];

/// What a call asks to change. The outer `Option` is "given"; an inner `None` (JSON `null`) means "back to the
/// default", which only an update can ask for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Look {
    pub color: Option<Option<Color>>,
    pub text_color: Option<Option<Color>>,
    pub border_color: Option<Option<Color>>,
    pub border_width: Option<Option<f64>>,
    pub font_size: Option<Option<f64>>,
    pub align: Option<Option<Align>>,
    pub opacity: Option<Option<f64>>,
    pub locked: Option<bool>,
}

/// Where `color` lives for a kind.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Main {
    StickyBackground,
    LineColor,
    TextColor,
    Fill,
}

fn main_colour(kind: &ItemKind) -> Option<Main> {
    match kind {
        ItemKind::Sticky { .. } => Some(Main::StickyBackground),
        ItemKind::Connector { .. } | ItemKind::Ink { .. } => Some(Main::LineColor),
        ItemKind::Text { .. } => Some(Main::TextColor),
        ItemKind::Shape { .. }
        | ItemKind::Frame { .. }
        | ItemKind::Table { .. }
        | ItemKind::Chart { .. }
        | ItemKind::MindMap { .. }
        | ItemKind::Kanban { .. }
        | ItemKind::Agent { .. }
        | ItemKind::AgentNote { .. }
        | ItemKind::FileTree { .. }
        | ItemKind::Browser { .. } => Some(Main::Fill),
        ItemKind::Image { .. }
        | ItemKind::LinkPreview { .. }
        | ItemKind::Embed { .. }
        | ItemKind::Document { .. }
        | ItemKind::Group => None,
    }
}

fn has_words(kind: &ItemKind) -> bool {
    matches!(kind, ItemKind::Sticky { .. } | ItemKind::Text { .. } | ItemKind::Shape { .. })
}

fn has_border(kind: &ItemKind) -> bool {
    matches!(
        kind,
        ItemKind::Shape { .. }
            | ItemKind::Frame { .. }
            | ItemKind::Table { .. }
            | ItemKind::Chart { .. }
            | ItemKind::MindMap { .. }
            | ItemKind::Kanban { .. }
    )
}

fn colour(spec: &Obj<'_>, key: &str, update: bool) -> Outcome<Option<Option<Color>>> {
    match spec.raw(key) {
        None => Ok(None),
        Some(Value::Null) if update => Ok(Some(None)),
        Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(Some(color::parse(text, &spec.path_of(key))?))),
        Some(_) => Err(Failure::new(format!("{} must be a colour name or #rrggbb.", spec.path_of(key)))),
    }
}

fn number(spec: &Obj<'_>, key: &str, min: f64, max: f64, update: bool) -> Outcome<Option<Option<f64>>> {
    if update && spec.raw(key).is_some_and(Value::is_null) {
        return Ok(Some(None));
    }
    Ok(spec.num_in(key, min, max)?.map(Some))
}

/// Reads the look fields of a spec. `update` lets `null` mean "back to the default".
pub fn read(spec: &Obj<'_>, update: bool) -> Outcome<Look> {
    let align = if update && spec.raw("align").is_some_and(Value::is_null) {
        Some(None)
    } else {
        spec.choice("align", ALIGNS)?.map(Align::from_tag)
    };
    Ok(Look {
        color: colour(spec, "color", update)?,
        text_color: colour(spec, "text_color", update)?,
        border_color: colour(spec, "border_color", update)?,
        border_width: number(spec, "border_width", 0.0, 100.0, update)?,
        font_size: number(spec, "font_size", 4.0, 400.0, update)?,
        align,
        opacity: number(spec, "opacity", 0.0, 1.0, update)?,
        locked: spec.bool("locked")?,
    })
}

/// The type name an error uses for a kind.
pub fn type_name(kind: &ItemKind) -> &'static str {
    match kind {
        ItemKind::LinkPreview { .. } => "link",
        other => other.tag(),
    }
}

/// "a sticky", "an image".
pub fn a_type(kind: &ItemKind) -> String {
    let name = type_name(kind);
    let article = if name.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" };
    format!("{article} {name}")
}

/// Writes a look onto an item's kind and style, refusing a field the kind has no place for.
pub fn apply(look: &Look, kind: &mut ItemKind, style: &mut Style, path: &str) -> Outcome<()> {
    let label = a_type(kind);
    let refuse = |field: &str| Failure::new(format!("{path}.{field} does not apply to {label} item."));
    if let Some(value) = look.color {
        match main_colour(kind) {
            Some(Main::StickyBackground) => {
                if let ItemKind::Sticky { background, .. } = kind {
                    *background = value;
                }
            }
            Some(Main::LineColor) => match kind {
                ItemKind::Connector { color, .. } | ItemKind::Ink { color, .. } => *color = value,
                _ => {}
            },
            Some(Main::TextColor) => {
                if look.text_color.is_some() {
                    return Err(Failure::new(format!(
                        "{path}: a text item's color is its text colour; give color or text_color, not both."
                    )));
                }
                style.text_color = value;
            }
            Some(Main::Fill) => style.fill = value,
            None => return Err(refuse("color")),
        }
    }
    if let Some(value) = look.text_color {
        if !has_words(kind) {
            return Err(refuse("text_color"));
        }
        style.text_color = value;
    }
    if let Some(value) = look.border_color {
        if !has_border(kind) {
            return Err(refuse("border_color"));
        }
        style.stroke = value;
    }
    if let Some(value) = look.border_width {
        if !has_border(kind) {
            return Err(refuse("border_width"));
        }
        style.stroke_width = value;
    }
    if let Some(value) = look.font_size {
        if !has_words(kind) {
            return Err(refuse("font_size"));
        }
        style.font_size = value;
    }
    if let Some(value) = look.align {
        if !has_words(kind) {
            return Err(refuse("align"));
        }
        style.align = value;
    }
    if let Some(value) = look.opacity {
        if matches!(kind, ItemKind::Group) {
            return Err(refuse("opacity"));
        }
        style.opacity = value;
    }
    if let Some(locked) = look.locked {
        style.locked = locked;
    }
    Ok(())
}

/// A colour as an agent writes it: the swatch name when it is one, else hex.
pub fn show(color: Color) -> Value {
    match color::name_of(color) {
        Some(name) => json!(name),
        None => json!(color.to_hex()),
    }
}

/// The look of an item as `read_board` reports it: only what differs from the default.
pub fn describe(kind: &ItemKind, style: &Style, out: &mut Map<String, Value>) {
    let main = match kind {
        ItemKind::Sticky { background, .. } => *background,
        ItemKind::Connector { color, .. } | ItemKind::Ink { color, .. } => *color,
        ItemKind::Text { .. } => style.text_color,
        _ if main_colour(kind) == Some(Main::Fill) => style.fill,
        _ => None,
    };
    if let Some(color) = main {
        out.insert("color".into(), show(color));
    }
    if has_words(kind)
        && !matches!(kind, ItemKind::Text { .. })
        && let Some(color) = style.text_color
    {
        out.insert("text_color".into(), show(color));
    }
    if let Some(color) = style.stroke {
        out.insert("border_color".into(), show(color));
    }
    if let Some(width) = style.stroke_width {
        out.insert("border_width".into(), json!(width));
    }
    if let Some(size) = style.font_size {
        out.insert("font_size".into(), json!(size));
    }
    if let Some(align) = style.align {
        out.insert("align".into(), json!(align.tag()));
    }
    if let Some(opacity) = style.opacity
        && opacity < 1.0
    {
        out.insert("opacity".into(), json!(opacity));
    }
    if style.locked {
        out.insert("locked".into(), json!(true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vellum_doc::StyledText;

    #[test]
    fn color_lands_where_each_kind_keeps_it() {
        let spec = json!({ "color": "blue", "opacity": 0.5 });
        let look = read(&Obj::at(&spec, "items[0]").unwrap(), false).unwrap();

        let mut sticky = ItemKind::Sticky { text: StyledText::default(), background: None };
        let mut style = Style::default();
        apply(&look, &mut sticky, &mut style, "items[0]").unwrap();
        assert!(matches!(sticky, ItemKind::Sticky { background: Some(c), .. } if c == Color::rgb(0x86, 0xB4, 0xF9)));
        assert_eq!(style.fill, None);

        let mut shape = ItemKind::Shape { form: String::new(), text: StyledText::default() };
        let mut style = Style::default();
        apply(&look, &mut shape, &mut style, "items[0]").unwrap();
        assert_eq!(style.fill, Some(Color::rgb(0x86, 0xB4, 0xF9)));
        let mut out = Map::new();
        describe(&shape, &style, &mut out);
        assert_eq!(Value::Object(out), json!({ "color": "blue", "opacity": 0.5 }));

        let mut image = ItemKind::Image { asset_id: String::new(), crop: None };
        let error = apply(&look, &mut image, &mut Style::default(), "items[0]").unwrap_err().message;
        assert_eq!(error, "items[0].color does not apply to an image item.");
    }

    #[test]
    fn null_resets_only_in_an_update() {
        let spec = json!({ "color": null, "align": null });
        let look = read(&Obj::at(&spec, "items[0]").unwrap(), true).unwrap();
        assert_eq!(look.color, Some(None));
        assert_eq!(look.align, Some(None));
        let look = read(&Obj::at(&spec, "items[0]").unwrap(), false).unwrap();
        assert_eq!(look, Look::default());
    }
}
