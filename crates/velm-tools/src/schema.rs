//! The tools' definitions: name, description and JSON Schema (draft 7) of the arguments. One source for both routers:
//! the Rust router reads [`definitions`]; the TypeScript reads the same JSON from
//! `src/backend/agent/velm-tool-definitions.json`, which a test here keeps identical.

use serde_json::{Value, json};

use crate::color;
use crate::geometry;
use crate::images;
use crate::items;
use crate::layout;
use crate::look;
use crate::read;
use crate::shapes;
use crate::tools;
use crate::widgets::{chart, mindmap};

fn board() -> Value {
    json!({ "type": "string", "description": "The board: its id from velm_list_boards, or its exact title." })
}

fn colour(what: &str) -> Value {
    json!({
        "type": "string",
        "description": format!("{what} A name ({}) or #rrggbb.", color::names().join(", ")),
    })
}

fn colour_too(what: &str) -> Value {
    json!({ "type": "string", "description": format!("{what} A name as for color, or #rrggbb.") })
}

fn number(description: &str) -> Value {
    json!({ "type": "number", "description": description })
}

fn layout_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "description": description,
        "properties": {
            "type": { "type": "string", "enum": layout::KINDS, "description": "grid (default; about square unless columns is given), row, column, or flow (rows that wrap at max_width)." },
            "columns": { "type": "integer", "minimum": 1, "maximum": 100, "description": "Columns of a grid." },
            "gap": number("Space between items. Default 40."),
            "x": number("Left edge of the laid-out group. Give with y."),
            "y": number("Top edge of the laid-out group. Give with x."),
            "max_width": number("Where a flow wraps. Default 2000."),
        },
        "additionalProperties": false,
    })
}

fn look_properties(map: &mut serde_json::Map<String, Value>) {
    map.insert("color".into(), colour("The item's main colour: a sticky's colour, a shape's fill, a frame's background, a connector's line, a text item's words, a table/chart/kanban/mind map's background. null (update only) goes back to the default."));
    map.insert("text_color".into(), colour_too("Colour of the words on a sticky or shape."));
    map.insert("border_color".into(), colour_too("Outline of a shape, frame, table, chart, kanban or mind map."));
    map.insert("border_width".into(), number("Outline width, 0 to 100."));
    map.insert("font_size".into(), number("Font size of the words on a sticky, text item or shape, 4 to 400. Left out, words on a sticky or shape take the size that fits, and a text item's are 18, or 48, 36 or 24 when it is only a #, ## or ### heading."));
    map.insert("align".into(), json!({ "type": "string", "enum": look::ALIGNS, "description": "Alignment of the words on a sticky, text item or shape." }));
    map.insert("opacity".into(), number("0 (invisible) to 1 (default)."));
    map.insert("locked".into(), json!({ "type": "boolean", "description": "A locked item cannot be moved, changed or deleted until it is unlocked." }));
}

fn connector_properties(map: &mut serde_json::Map<String, Value>, update: bool) {
    let end = |which: &str| {
        json!({
            "description": format!(
                "Connector {which}: an item id{} or {{\"x\": …, \"y\": …}} on the board.",
                if update { "" } else { " or the ref of an item in this call," }
            ),
            "anyOf": [
                { "type": "string" },
                { "type": "object", "properties": { "x": { "type": "number" }, "y": { "type": "number" } }, "required": ["x", "y"], "additionalProperties": false },
            ],
        })
    };
    let anchor = json!({
        "description": format!("Where the connector meets that item: {} (auto, the default, is the edge facing the other end), or [x, y] fractions of its box.", geometry::ANCHOR_NAMES.join(", ")),
        "anyOf": [
            { "type": "string", "enum": geometry::ANCHOR_NAMES },
            { "type": "array", "items": { "type": "number", "minimum": 0, "maximum": 1 }, "minItems": 2, "maxItems": 2 },
        ],
    });
    map.insert("from".into(), end("start"));
    map.insert("to".into(), end("end"));
    map.insert("from_anchor".into(), anchor.clone());
    map.insert("to_anchor".into(), anchor);
    map.insert("start_arrow".into(), json!({ "type": "string", "enum": items::ARROWS, "description": "Connector arrowhead at the start. Default none." }));
    map.insert("end_arrow".into(), json!({ "type": "string", "enum": items::ARROWS, "description": "Connector arrowhead at the end. Default arrow." }));
    map.insert("routing".into(), json!({ "type": "string", "enum": items::ROUTINGS, "description": "Connector path. Default straight." }));
    map.insert("dash".into(), json!({ "type": "string", "enum": items::DASHES, "description": "Connector line. Default solid." }));
    map.insert("thickness".into(), number("Connector line width, 0.5 to 50. Default 2."));
    map.insert("label".into(), json!({ "type": ["string", "null"], "description": "Connector text, in the middle of the line. Markdown." }));
    map.insert("labels".into(), json!({
        "type": "array",
        "description": "Connector texts at positions along the line (0 start, 1 end). Instead of label.",
        "items": { "type": "object", "properties": { "text": { "type": "string" }, "position": { "type": "number", "minimum": 0, "maximum": 1 } }, "required": ["text"], "additionalProperties": false },
    }));
}

fn cell() -> Value {
    json!({ "type": ["string", "number", "boolean", "null"] })
}

fn rows() -> Value {
    json!({ "type": "array", "description": "Every row, each an array of cell texts.", "items": { "type": "array", "items": cell() } })
}

fn series() -> Value {
    json!({
        "type": "array",
        "description": "Data series: {\"name\", \"values\": [one number or null per category]}; for a scatter {\"name\", \"points\": [[x, y], …]}.",
        "items": {
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "values": { "type": "array", "items": { "type": ["number", "null"] } },
                "points": { "type": "array", "items": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 } },
            },
            "additionalProperties": false,
        },
    })
}

fn chart_properties(map: &mut serde_json::Map<String, Value>) {
    map.insert("chart".into(), json!({ "type": "string", "enum": chart::KINDS, "description": "Chart kind. Default bar." }));
    map.insert("categories".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "Chart category names (the x axis, or a pie's slices)." }));
    map.insert("series".into(), series());
    map.insert("legend".into(), json!({ "type": "string", "enum": chart::LEGENDS, "description": "Chart legend place. Default top." }));
    map.insert("value_labels".into(), json!({ "type": "string", "enum": chart::VALUE_LABELS, "description": "Which chart values are written on the chart. Default none." }));
    map.insert("gridlines".into(), json!({ "type": "boolean", "description": "Chart gridlines. Default true." }));
}

fn mind_node() -> Value {
    json!({
        "type": "object",
        "description": "A mind map node: {\"text\", \"children\": [nodes]}.",
        "properties": {
            "text": { "type": "string" },
            "children": { "type": "array", "items": { "type": "object", "description": "{\"text\", \"children\"}" } },
        },
        "required": ["text"],
        "additionalProperties": false,
    })
}

fn add_item() -> Value {
    let mut p = serde_json::Map::new();
    p.insert("type".into(), json!({ "type": "string", "enum": items::TYPES, "description": "What to make." }));
    p.insert("ref".into(), json!({ "type": "string", "description": "A name for this new item, so a connector, frame or contains list later in this call can name it. Letters, digits, _ - . : (no @)." }));
    p.insert("x".into(), number("Centre x on the board. With y. Leave both out to let Velm place it (beside the content, or on the frame given)."));
    p.insert("y".into(), number("Centre y on the board (y grows downward). With x."));
    p.insert("width".into(), number("Width. Defaults: sticky 199, text and shape fit their words, frame 1600, table/kanban/mind map fit their content, chart 480, link 320, image its own size up to 1200."));
    p.insert("height".into(), number("Height. Defaults: sticky 228, frame 900, chart 320; the others fit their content at the width they have. An image or mind map keeps its shape when only width or height is given."));
    p.insert("rotation".into(), number("Degrees clockwise."));
    p.insert("frame".into(), json!({ "type": "string", "description": "Put it on this frame (an id, or the ref of a frame made in this call). With no x and y it is placed below what is already there and the frame grows to fit. An item given x and y on a frame belongs to it anyway." }));
    p.insert("text".into(), json!({ "type": "string", "description": "Words of a sticky, text item or shape. Markdown: **bold**, *italic*, ~~strike~~, <u>underline</u>, [link](url), and lists: \"- item\", \"1. item\", \"- [ ] item\" and \"- [x] item\", with two spaces of indent per level. \"# Title\" is a bold line." }));
    p.insert("shape".into(), json!({ "type": "string", "enum": shapes::NAMES, "description": "Shape form. Default rectangle." }));
    p.insert("title".into(), json!({ "type": "string", "description": "Title of a frame (default \"Frame\"), kanban (default \"Kanban\") or link card." }));
    p.insert("contains".into(), json!({ "type": "array", "items": { "type": "string" }, "description": "Frame only: ids or refs of the items it is made around (they become its contents). Without x, y, width and height it fits them with a margin." }));
    p.insert("rows".into(), rows());
    p.insert("row_count".into(), json!({ "type": "integer", "minimum": 1, "maximum": 500, "description": "Table: rows of an empty table (default 3) when rows is not given." }));
    p.insert("column_count".into(), json!({ "type": "integer", "minimum": 1, "maximum": 50, "description": "Table: columns of an empty table (default 3)." }));
    p.insert("header_rows".into(), json!({ "type": "integer", "minimum": 0, "description": "Table: header rows at the top. Default 1." }));
    p.insert("header_columns".into(), json!({ "type": "integer", "minimum": 0, "description": "Table: header columns at the left. Default 0." }));
    chart_properties(&mut p);
    p.insert("columns".into(), json!({
        "type": "array",
        "description": "Kanban columns, left to right. Default To do, Doing, Done.",
        "items": { "type": "object", "properties": { "title": { "type": "string" }, "wip_limit": { "type": "integer", "minimum": 1 }, "cards": { "type": "array", "items": { "type": "string" } } }, "required": ["title"], "additionalProperties": false },
    }));
    p.insert("root".into(), mind_node());
    p.insert("layout".into(), json!({ "type": "string", "enum": mindmap::LAYOUTS, "description": "Mind map layout. Default right." }));
    p.insert("connectors".into(), json!({ "type": "string", "enum": mindmap::CONNECTORS, "description": "Mind map branch lines. Default curve." }));
    p.insert("url".into(), json!({ "type": "string", "description": "Image: an http(s) address of a PNG, JPEG, GIF, WebP or BMP (64 MB at most; one call brings 20 pictures and 256 MB at most, downloaded within 2 minutes in all). Link: the address the card opens." }));
    p.insert("path".into(), json!({ "type": "string", "description": "Image: an absolute path of a picture file." }));
    p.insert("data".into(), json!({ "type": "string", "description": "Image: the picture's bytes in base64, or a data: URL. For small pictures: one call is at most 16 MB in all, so give a big picture as url or path." }));
    p.insert("asset_id".into(), json!({ "type": "string", "description": "Image: a picture already in Velm (the asset_id velm_read_board reports)." }));
    p.insert("description".into(), json!({ "type": "string", "description": "Link card: a line under its title." }));
    connector_properties(&mut p, false);
    look_properties(&mut p);
    json!({ "type": "object", "properties": p, "required": ["type"], "additionalProperties": false })
}

fn update_item() -> Value {
    let mut p = serde_json::Map::new();
    p.insert("id".into(), json!({ "type": "string", "description": "The item's id, like \"42@7\"." }));
    p.insert("x".into(), number("New centre x. With y. Whatever is on a frame or group moves with it."));
    p.insert("y".into(), number("New centre y. With x."));
    p.insert("dx".into(), number("Move right by this much (negative: left). With dy, instead of x and y."));
    p.insert("dy".into(), number("Move down by this much (negative: up). With dx."));
    p.insert("width".into(), number("New width."));
    p.insert("height".into(), number("New height."));
    p.insert("rotation".into(), number("Degrees clockwise."));
    p.insert("text".into(), json!({ "type": "string", "description": "New words of a sticky, text item or shape (markdown, as in velm_add_items)." }));
    p.insert("title".into(), json!({ "type": ["string", "null"], "description": "New title of a frame or link card." }));
    p.insert("shape".into(), json!({ "type": "string", "enum": shapes::NAMES, "description": "New shape form." }));
    p.insert("frame".into(), json!({ "type": ["string", "null"], "description": "Put it on this frame (placed below what is there unless x and y are given); null takes it off its frame." }));
    p.insert("z".into(), json!({ "type": "string", "enum": ["front", "back"], "description": "Bring to the front of, or send to the back of, the items beside it." }));
    connector_properties(&mut p, true);
    p.insert("table".into(), json!({
        "type": "object",
        "description": "Table changes, applied in this order: rows (replaces every cell), remove_rows, remove_columns, add_rows, add_columns, set_cells, header_rows, header_columns. Indices start at 0.",
        "properties": {
            "rows": rows(),
            "set_cells": { "type": "array", "items": { "type": "object", "properties": { "row": { "type": "integer" }, "column": { "type": "integer" }, "text": cell() }, "required": ["row", "column"], "additionalProperties": false } },
            "add_rows": { "type": "array", "description": "Each {\"at\": index (default: at the end), \"cells\": [texts]}.", "items": { "type": "object", "properties": { "at": { "type": "integer" }, "cells": { "type": "array", "items": cell() } }, "additionalProperties": false } },
            "add_columns": { "type": "array", "description": "Each {\"at\": index (default: at the end), \"cells\": [texts, top to bottom]}.", "items": { "type": "object", "properties": { "at": { "type": "integer" }, "cells": { "type": "array", "items": cell() } }, "additionalProperties": false } },
            "remove_rows": { "type": "array", "items": { "type": "integer" } },
            "remove_columns": { "type": "array", "items": { "type": "integer" } },
            "header_rows": { "type": "integer", "minimum": 0 },
            "header_columns": { "type": "integer", "minimum": 0 },
        },
        "additionalProperties": false,
    }));
    let mut chart_map = serde_json::Map::new();
    chart_properties(&mut chart_map);
    p.insert("chart".into(), json!({
        "type": "object",
        "description": "Chart changes. New categories and series replace the data whole.",
        "properties": chart_map,
        "additionalProperties": false,
    }));
    let card_ref = "a card id (\"card3\") or its exact words";
    let column_ref = "a column id (\"col1\") or its exact title";
    p.insert("kanban".into(), json!({
        "type": "object",
        "description": format!("Kanban changes, applied in this order: title, remove_cards, remove_columns, add_columns, update_columns, add_cards, update_cards. A column is {column_ref}; a card is {card_ref}. velm_read_board shows the ids."),
        "properties": {
            "title": { "type": "string" },
            "add_columns": { "type": "array", "items": { "type": "object", "properties": { "title": { "type": "string" }, "wip_limit": { "type": "integer", "minimum": 1 }, "cards": { "type": "array", "items": { "type": "string" } }, "index": { "type": "integer", "minimum": 0 } }, "required": ["title"], "additionalProperties": false } },
            "update_columns": { "type": "array", "items": { "type": "object", "properties": { "column": { "type": "string" }, "title": { "type": "string" }, "wip_limit": { "type": ["integer", "null"], "description": "null removes the limit." }, "index": { "type": "integer", "minimum": 0, "description": "Move the column to this position." } }, "required": ["column"], "additionalProperties": false } },
            "remove_columns": { "type": "array", "items": { "type": "string" }, "description": "Removes the columns and their cards." },
            "add_cards": { "type": "array", "items": { "type": "object", "properties": { "column": { "type": "string" }, "label": { "type": "string" }, "index": { "type": "integer", "minimum": 0, "description": "Position in the column. Default: at the bottom." } }, "required": ["column", "label"], "additionalProperties": false } },
            "update_cards": { "type": "array", "items": { "type": "object", "properties": { "card": { "type": "string" }, "label": { "type": "string" }, "column": { "type": "string", "description": "Move the card to this column." }, "index": { "type": "integer", "minimum": 0 } }, "required": ["card"], "additionalProperties": false } },
            "remove_cards": { "type": "array", "items": { "type": "string" } },
        },
        "additionalProperties": false,
    }));
    p.insert("mindmap".into(), json!({
        "type": "object",
        "description": "Mind map changes, applied in this order: layout, connectors, remove, add, update. A node is its id (\"3v0\", from velm_read_board), \"root\", or its exact words.",
        "properties": {
            "layout": { "type": "string", "enum": mindmap::LAYOUTS },
            "connectors": { "type": "string", "enum": mindmap::CONNECTORS },
            "add": { "type": "array", "items": { "type": "object", "properties": { "parent": { "type": "string", "description": "Default root." }, "text": { "type": "string" }, "index": { "type": "integer", "minimum": 0 }, "children": { "type": "array", "items": { "type": "object", "description": "{\"text\", \"children\"}" } } }, "required": ["text"], "additionalProperties": false } },
            "update": { "type": "array", "items": { "type": "object", "properties": { "node": { "type": "string" }, "text": { "type": "string" }, "parent": { "type": "string", "description": "Move the node (and its branch) under this node." }, "index": { "type": "integer", "minimum": 0 }, "collapsed": { "type": "boolean" } }, "required": ["node"], "additionalProperties": false } },
            "remove": { "type": "array", "items": { "type": "string" }, "description": "Removes the nodes and everything under them." },
        },
        "additionalProperties": false,
    }));
    p.insert("url".into(), json!({ "type": "string", "description": "Image: a new picture from an http(s) address. Link card: a new address." }));
    p.insert("path".into(), json!({ "type": "string", "description": "Image: a new picture from an absolute file path." }));
    p.insert("data".into(), json!({ "type": "string", "description": "Image: a new picture as base64 or a data: URL (small pictures; a big one as url or path)." }));
    p.insert("asset_id".into(), json!({ "type": "string", "description": "Image: a picture already in Velm." }));
    p.insert("description".into(), json!({ "type": ["string", "null"], "description": "Link card: the line under its title." }));
    look_properties(&mut p);
    json!({ "type": "object", "properties": p, "required": ["id"], "additionalProperties": false })
}

/// Every tool's `{name, description, inputSchema}`.
pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "name": tools::LIST_BOARDS,
            "description": "List the user's Velm boards (whiteboards), newest change first: id, title, number of items, last change, folder. Deleted boards are left out unless include_deleted is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Only boards whose title or id contains this (case ignored)." },
                    "include_deleted": { "type": "boolean", "description": "Also list boards in Recently deleted." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "At most this many. Default 100." },
                },
                "additionalProperties": false,
            },
        }),
        json!({
            "name": tools::READ_BOARD,
            "description": "Read a Velm board: every item with its id, type, centre x/y, width, height, words (as markdown), colour and frame; connectors with the items they join; tables, charts, kanbans and mind maps with their content. Positions are board units, y grows downward. Long boards come in pages (next_offset). Give items to read those in full.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board": board(),
                    "items": { "type": "array", "items": { "type": "string" }, "description": "Only these item ids, in full (nothing shortened)." },
                    "frame": { "type": "string", "description": "Only what is on this frame (and the connectors to it)." },
                    "types": { "type": "array", "items": { "type": "string", "enum": read::TYPES }, "description": "Only items of these types." },
                    "query": { "type": "string", "description": "Only items whose words contain this (case ignored)." },
                    "offset": { "type": "integer", "minimum": 0, "description": "Start at this item (the next_offset of the last page)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 2000, "description": "At most this many items. Default 200." },
                },
                "required": ["board"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": tools::OPEN_BOARD,
            "description": "Show a Velm board to the user: CodeBot switches to its Velm tab with the board open, as if the user had opened it there. Use it when the user asks to see or open a board, or to show a board you made for them; never just to work on a board (the other tools do not need it open).",
            "inputSchema": {
                "type": "object",
                "properties": { "board": board() },
                "required": ["board"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": tools::CREATE_BOARD,
            "description": "Create an empty Velm board. Answers its id.",
            "inputSchema": {
                "type": "object",
                "properties": { "title": { "type": "string", "description": "The board's name, up to 200 characters." } },
                "required": ["title"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": tools::ADD_ITEMS,
            "description": "Add items to a Velm board in one change: sticky notes, text, shapes, frames, connectors, tables, charts, kanbans, mind maps, images and link cards. A Velm tab with the board open shows them at its next sync. x/y is an item's centre; leave it out and Velm lays the new items out beside the content (or on the frame named). Leave width and height out unless a size is asked for: each item then fits its words. Give items a ref to connect them or frame them in the same call. Answers each new item's id and place.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board": board(),
                    "items": { "type": "array", "minItems": 1, "maxItems": items::MAX_ITEMS, "items": add_item(), "description": "The items, made in this order (frames first, connectors last)." },
                    "layout": layout_schema("How items without x and y are laid out. Default: a grid beside the content (a flow on a frame)."),
                },
                "required": ["board", "items"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": tools::UPDATE_ITEMS,
            "description": "Change items on a Velm board in one change: move (a frame or group takes its contents along; an item moved onto or off a frame is re-filed as in Velm), resize, turn, recolour, rewrite words, reshape, reconnect connectors, move to or off a frame, bring to front, and edit the content of tables, charts, kanbans and mind maps. Give only what changes. A locked item is refused unless the same change unlocks it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board": board(),
                    "items": { "type": "array", "minItems": 1, "maxItems": crate::edit::MAX_CHANGES, "items": update_item(), "description": "One change per item, applied in order." },
                },
                "required": ["board", "items"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": tools::DELETE_ITEMS,
            "description": "Delete items from a Velm board. Deleting a frame or group deletes what is on it. Locked items are skipped. Connectors to a deleted item are deleted too unless delete_connectors is false.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board": board(),
                    "items": { "type": "array", "minItems": 1, "maxItems": crate::edit::MAX_DELETE, "items": { "type": "string" }, "description": "Ids of the items to delete." },
                    "delete_connectors": { "type": "boolean", "description": "Also delete connectors bound to a deleted item. Default true." },
                },
                "required": ["board", "items"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": tools::ARRANGE_ITEMS,
            "description": "Lay items out on a Velm board in a grid, row, column or flow, in the order given; connectors follow. With frame, the items go on that frame (which grows to fit); with frame and no items, tidies what is on the frame. Without x/y the group keeps its top-left corner.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board": board(),
                    "items": { "type": "array", "minItems": 1, "items": { "type": "string" }, "description": "Ids of the items, in layout order." },
                    "frame": { "type": "string", "description": "A frame's id: arrange on it." },
                    "layout": layout_schema("The layout. Default: an about-square grid (a flow on a frame), gap 40."),
                },
                "required": ["board"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": tools::EXPORT_BOARD,
            "description": "Export a Velm board, or one frame and what is in it, as Velm draws it: PNG (also shown to you, so you can look at the board), SVG (its text is in the answer when under 200 KB and save_to is not given) or PDF (one page per frame, so the board needs a frame). save_to writes the file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board": board(),
                    "format": { "type": "string", "enum": ["png", "svg", "pdf"], "description": "Default png." },
                    "frame": { "type": "string", "description": "A frame's id: only that frame and what is in it." },
                    "scale": { "type": "number", "minimum": 0.25, "maximum": 4, "description": "PNG only: pixels per board unit. Default 2. A PNG is at most 8192 pixels a side and 20 million pixels; a larger one is made smaller." },
                    "save_to": { "type": "string", "description": "An absolute path for a new file (never overwrites). Required for pdf." },
                },
                "required": ["board"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": tools::IMPORT_MIRO,
            "description": "Make a new Velm board from a Miro board the user copied (select all in Miro, copy): give the clipboard's HTML, or a file that holds it. Answers the new board and what could not come across.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "html": { "type": "string", "description": "The HTML Miro put on the clipboard." },
                    "path": { "type": "string", "description": "An absolute path of a file that holds that HTML." },
                    "title": { "type": "string", "description": "The new board's name, up to 120 characters. Default \"Miro import\"." },
                },
                "additionalProperties": false,
            },
        }),
    ]
}

/// Used by the image fields' docs; kept here so a new source field cannot be forgotten in the schema.
const _SOURCES: &[&str] = images::SOURCE_FIELDS;

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field a tool reads is in its schema, and the schema names no field the tool refuses.
    #[test]
    fn the_schemas_name_exactly_the_fields_the_tools_read() {
        let defs = definitions();
        assert_eq!(defs.len(), tools::TOOL_NAMES.len());
        for (def, name) in defs.iter().zip(tools::TOOL_NAMES) {
            assert_eq!(def["name"], name);
        }
        let add = add_item();
        let mut add_fields: Vec<&str> = add["properties"].as_object().unwrap().keys().map(String::as_str).collect();
        add_fields.sort_unstable();
        let mut wanted: Vec<&str> = [
            vec!["type", "ref", "x", "y", "width", "height", "rotation", "frame", "text", "shape", "title", "contains"],
            crate::widgets::table::ADD_FIELDS.to_vec(),
            chart::FIELDS.to_vec(),
            crate::widgets::kanban::ADD_FIELDS.to_vec(),
            mindmap::ADD_FIELDS.to_vec(),
            images::SOURCE_FIELDS.to_vec(),
            vec!["description", "from", "to", "from_anchor", "to_anchor", "start_arrow", "end_arrow", "routing", "dash", "thickness", "label", "labels"],
            look::FIELDS.to_vec(),
        ]
        .concat();
        wanted.sort_unstable();
        wanted.dedup();
        assert_eq!(add_fields, wanted);
        let update = update_item();
        let mut update_fields: Vec<&str> = update["properties"].as_object().unwrap().keys().map(String::as_str).collect();
        update_fields.sort_unstable();
        let mut fields = crate::edit::FIELDS.to_vec();
        fields.sort_unstable();
        assert_eq!(update_fields, fields);
    }
}
