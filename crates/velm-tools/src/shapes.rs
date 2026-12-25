//! Shape names, both ways. A shape item stores its geometry as a JSON token of `vellum_shapes::Shape`
//! (`crates/vellum-app/src/shapes.rs` encodes it with serde_json); the names here are the palette's, with the
//! flowchart names as aliases.

use vellum_shapes::{ArrowForm, Direction, Shape};

/// Every name a tool accepts, in palette order (aliases after).
pub const NAMES: &[&str] = &[
    "rectangle",
    "rounded_rectangle",
    "ellipse",
    "circle",
    "triangle",
    "right_triangle",
    "diamond",
    "parallelogram",
    "trapezoid",
    "pentagon",
    "hexagon",
    "octagon",
    "star",
    "cross",
    "arrow_right",
    "arrow_left",
    "arrow_up",
    "arrow_down",
    "double_arrow",
    "chevron",
    "notched_arrow",
    "bent_arrow",
    "speech_bubble",
    "cylinder",
    "cloud",
    "heart",
    "arc",
    "wedge",
    "terminator",
    "document",
    "multi_document",
    "manual_input",
    "manual_operation",
    "predefined_process",
    "internal_storage",
    "direct_data",
    "stored_data",
    "delay",
    "display",
    "merge",
    "or",
    "summing_junction",
    "off_page_connector",
    "database",
    "process",
    "decision",
    "data",
    "preparation",
    "start_end",
];

/// The shape a name stands for.
pub fn from_name(name: &str) -> Option<Shape> {
    Some(match name {
        "rectangle" | "process" => Shape::Rectangle,
        "rounded_rectangle" => Shape::rounded_rectangle(),
        "ellipse" | "circle" => Shape::Ellipse,
        "triangle" => Shape::triangle(),
        "right_triangle" => Shape::RightTriangle,
        "diamond" | "decision" => Shape::Diamond,
        "parallelogram" | "data" => Shape::parallelogram(),
        "trapezoid" => Shape::trapezoid(),
        "pentagon" => Shape::pentagon(),
        "hexagon" | "preparation" => Shape::hexagon(),
        "octagon" => Shape::octagon(),
        "star" => Shape::star(),
        "cross" => Shape::cross(),
        "arrow_right" => Shape::arrow(ArrowForm::Simple, Direction::Right),
        "arrow_left" => Shape::arrow(ArrowForm::Simple, Direction::Left),
        "arrow_up" => Shape::arrow(ArrowForm::Simple, Direction::Up),
        "arrow_down" => Shape::arrow(ArrowForm::Simple, Direction::Down),
        "double_arrow" => Shape::arrow(ArrowForm::Double, Direction::Right),
        "chevron" => Shape::arrow(ArrowForm::Chevron, Direction::Right),
        "notched_arrow" => Shape::arrow(ArrowForm::Notched, Direction::Right),
        "bent_arrow" => Shape::arrow(ArrowForm::Bent, Direction::Right),
        "speech_bubble" => Shape::speech_bubble(),
        "cylinder" => Shape::cylinder(),
        "cloud" => Shape::Cloud,
        "heart" => Shape::Heart,
        "arc" => Shape::arc(),
        "wedge" => Shape::wedge(),
        "terminator" | "start_end" => Shape::Terminator,
        "document" => Shape::document(),
        "multi_document" => Shape::multi_document(),
        "manual_input" => Shape::manual_input(),
        "manual_operation" => Shape::manual_operation(),
        "predefined_process" => Shape::predefined_process(),
        "internal_storage" => Shape::internal_storage(),
        "direct_data" => Shape::direct_data(),
        "stored_data" => Shape::stored_data(),
        "delay" => Shape::Delay,
        "display" => Shape::display(),
        "merge" => Shape::flowchart_merge(),
        "or" => Shape::or(),
        "summing_junction" => Shape::SummingJunction,
        "off_page_connector" => Shape::off_page_connector(),
        "database" => Shape::database(),
        _ => return None,
    })
}

/// The token stored in the document for a shape (`vellum-app`'s `shapes::encode`).
pub fn encode(shape: &Shape) -> String {
    serde_json::to_string(shape).unwrap_or_default()
}

/// A stored token back to a shape. The app draws an unreadable token as a rectangle, so this does too.
pub fn decode(token: &str) -> Shape {
    serde_json::from_str(token).unwrap_or(Shape::Rectangle)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Room {
    pub across: f64,
    pub down: f64,
    pub lowest: f64,
}

pub fn room(shape: &Shape) -> Room {
    let (across, down, lowest) = match shape {
        Shape::Rectangle | Shape::RoundedRectangle { .. } => (1.0, 1.0, 0.5),
        Shape::Terminator => (0.8, 0.76, 0.4),
        Shape::Parallelogram { .. } | Shape::Trapezoid { .. } | Shape::ManualOperation { .. } => (0.65, 1.0, 0.5),
        Shape::PredefinedProcess { .. }
        | Shape::InternalStorage { .. }
        | Shape::ManualInput { .. }
        | Shape::DirectData { .. }
        | Shape::StoredData { .. }
        | Shape::Delay
        | Shape::Display { .. } => (0.7, 0.75, 0.5),
        Shape::Arrow { direction: Direction::Left | Direction::Right, .. } => (0.7, 0.5, 0.5),
        Shape::Arrow { .. } => (0.5, 0.7, 1.0),
        Shape::Diamond => (0.5, 0.5, 0.6),
        Shape::RegularPolygon { sides: 6, .. } => (0.68, 0.68, 0.6),
        Shape::Document { .. } | Shape::MultiDocument { .. } | Shape::SpeechBubble { .. } => (0.85, 0.65, 0.65),
        Shape::Cylinder { .. } | Shape::Database { .. } => (1.0, 0.6, 0.7),
        Shape::Cloud => (0.64, 0.52, 0.65),
        Shape::RegularPolygon { sides: 3, .. } | Shape::RightTriangle | Shape::Star { .. } => (0.5, 0.5, 1.0),
        _ => (0.7, 0.7, 1.0),
    };
    Room { across, down, lowest }
}

/// The name a shape is read back as: the palette name where one fits, else the shape's own kind.
pub fn name_of(shape: &Shape) -> String {
    match shape {
        Shape::RegularPolygon { sides: 3, rotation_deg } if (*rotation_deg - 90.0).abs() < 1e-3 => "merge".into(),
        Shape::RegularPolygon { sides: 3, .. } => "triangle".into(),
        Shape::RegularPolygon { sides: 5, .. } => "pentagon".into(),
        Shape::RegularPolygon { sides: 6, .. } => "hexagon".into(),
        Shape::RegularPolygon { sides: 8, .. } => "octagon".into(),
        Shape::RegularPolygon { sides, .. } => format!("polygon_{sides}"),
        Shape::Arrow { form, direction, .. } => match (form, direction) {
            (ArrowForm::Simple, Direction::Right) => "arrow_right".into(),
            (ArrowForm::Simple, Direction::Left) => "arrow_left".into(),
            (ArrowForm::Simple, Direction::Up) => "arrow_up".into(),
            (ArrowForm::Simple, Direction::Down) => "arrow_down".into(),
            (ArrowForm::Double, _) => "double_arrow".into(),
            (ArrowForm::Chevron, _) => "chevron".into(),
            (ArrowForm::Notched, _) => "notched_arrow".into(),
            (ArrowForm::Bent, _) => "bent_arrow".into(),
        },
        other => other.name().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_makes_a_shape_that_reads_back_as_a_known_name() {
        for name in NAMES {
            let shape = from_name(name).unwrap_or_else(|| panic!("{name}"));
            let back = decode(&encode(&shape));
            assert_eq!(back, shape, "{name} did not survive its token");
            let read = name_of(&back);
            assert!(from_name(&read).is_some(), "{name} reads back as {read}, which is not a name");
            assert_eq!(from_name(&read), Some(shape), "{name} -> {read}");
        }
    }

    #[test]
    fn the_palette_is_covered() {
        for shape in vellum_shapes::CATALOGUE {
            let name = name_of(shape);
            assert_eq!(from_name(&name).as_ref(), Some(shape), "{name}");
        }
    }

    #[test]
    fn a_bad_token_is_a_rectangle_like_in_the_app() {
        assert_eq!(decode("{nope"), Shape::Rectangle);
    }
}
