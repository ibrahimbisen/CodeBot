//! Kanban boards: a `vellum_flow::kanban::Kanban` stored as a serde_json token (`crates/vellum-app/src/kanban.rs`).
//! Columns are named `col<N>` and cards `card<N>` (the model's own ids, stable across edits).

use serde_json::{Value, json};
use vellum_flow::kanban::Kanban;
use vellum_flow::{CardId, ColumnId, Slot};

use crate::answer::{Failure, Outcome};
use crate::args::{Obj, index_path};
use crate::measure::{LEADING, extent};

const MAX_COLUMNS: usize = 30;
const MAX_CARDS: usize = 500;
const MAX_LABEL: usize = 1000;

const WORDS: f64 = 14.0;
const PADDING: f64 = 20.0;
const TITLE: f64 = 36.0;
const COLUMN: f64 = 640.0 / 3.0;
const LEAST_COLUMN: f64 = 160.0;
const COLUMN_GAP: f64 = 20.0;
const HEAD: f64 = 32.0;
const NAME_SIDES: f64 = 26.0;
const CARD: f64 = 48.0;
const CARD_GAP: f64 = 12.0;
const CARD_SIDES: f64 = 28.0;
const CARD_ENDS: f64 = 28.0;
const LEAST_STACK: f64 = CARD * 2.0 + CARD_GAP;

/// The fields a kanban item takes when it is made (`title` is shared with other kinds).
pub const ADD_FIELDS: &[&str] = &["title", "columns"];
/// The fields of an update's `kanban` object.
pub const EDIT_FIELDS: &[&str] =
    &["title", "add_columns", "update_columns", "remove_columns", "add_cards", "update_cards", "remove_cards"];

pub fn encode(board: &Kanban) -> String {
    serde_json::to_string(board).unwrap_or_default()
}

pub fn decode(token: &str) -> Option<Kanban> {
    serde_json::from_str(token).ok()
}

/// `{title, wip_limit?, cards?}` entries into a board.
fn add_columns(board: &mut Kanban, spec: &Obj<'_>, key: &str) -> Outcome<()> {
    let Some(columns) = spec.arr_len(key, 1, MAX_COLUMNS)? else { return Ok(()) };
    for (i, column) in columns.iter().enumerate() {
        let column = Obj::at(column, index_path(spec.path(), key, i))?;
        column.allow(&["title", "wip_limit", "cards", "index"])?;
        if board.columns().len() >= MAX_COLUMNS {
            return Err(Failure::new(format!("{}: a kanban can have at most {MAX_COLUMNS} columns.", spec.path())));
        }
        let title = column.req_text("title", 200)?;
        let id = match column.int_in("index", 0, MAX_COLUMNS as i64)? {
            Some(index) => board.insert_column((index as usize).min(board.columns().len()), title),
            None => board.add_column(title),
        };
        if let Some(limit) = column.int_in("wip_limit", 1, 1000)? {
            board.set_wip_limit(id, Some(limit as usize)).map_err(|e| Failure::new(e.to_string()))?;
        }
        if let Some(cards) = column.strings("cards", 0, MAX_CARDS)? {
            for (k, label) in cards.into_iter().enumerate() {
                check_label(label, &format!("{}[{k}]", column.path_of("cards")))?;
                board.add_card(id, label).map_err(|e| Failure::new(e.to_string()))?;
            }
        }
    }
    Ok(())
}

fn check_label(label: &str, path: &str) -> Outcome<()> {
    if label.chars().count() > MAX_LABEL {
        return Err(Failure::new(format!("{path} must be at most {MAX_LABEL} characters.")));
    }
    Ok(())
}

/// A new kanban: `title` (default "Kanban") and `columns` (default To do, Doing, Done, empty).
pub fn build(spec: &Obj<'_>) -> Outcome<Kanban> {
    let mut board = Kanban::new(spec.text("title", 200, false)?.unwrap_or("Kanban"));
    if spec.has("columns") {
        add_columns(&mut board, spec, "columns")?;
    } else {
        for title in ["To do", "Doing", "Done"] {
            board.add_column(title);
        }
    }
    if board.card_count() > MAX_CARDS {
        return Err(Failure::new(format!("{}: a kanban can hold at most {MAX_CARDS} cards.", spec.path())));
    }
    Ok(board)
}

pub fn natural_size(board: &Kanban, wide: Option<f64>) -> (f64, f64) {
    let count = board.columns().len().max(1) as f64;
    let around = PADDING * 2.0 + COLUMN_GAP * (count - 1.0);
    let width = wide.unwrap_or_else(|| (count * COLUMN + around).round());
    let column = ((width - around) / count).max(LEAST_COLUMN);
    let high = |words: &str, sides: f64| extent(words, WORDS, false, Some(column - sides)).1;
    let number = |cards: usize| extent(&cards.to_string(), WORDS, false, None).0;
    let names = board
        .columns()
        .iter()
        .map(|column| high(column.title(), NAME_SIDES + number(column.cards().len())))
        .fold(WORDS * LEADING, f64::max);
    let stack = board
        .columns()
        .iter()
        .map(|column| {
            let cards: f64 = column.cards().iter().map(|card| (high(card.label(), CARD_SIDES) + CARD_ENDS).max(CARD)).sum();
            cards + CARD_GAP * column.cards().len().saturating_sub(1) as f64
        })
        .fold(LEAST_STACK, f64::max);
    (width, (PADDING * 2.0 + TITLE + HEAD + names + stack).round())
}

pub fn wider(width: f64, had: usize, has: usize) -> f64 {
    if had == 0 || has == 0 {
        return width;
    }
    let (had, has) = (had as f64, has as f64);
    let step = ((width - PADDING * 2.0 + COLUMN_GAP) / had).max(LEAST_COLUMN + COLUMN_GAP);
    width.max(had * step + PADDING * 2.0 - COLUMN_GAP) + step * (has - had)
}

/// A column by id (`col2`) or by exact title.
fn column(board: &Kanban, reference: &str, path: &str) -> Outcome<ColumnId> {
    let by_id = reference
        .strip_prefix("col")
        .and_then(|n| n.parse::<u64>().ok())
        .and_then(|raw| serde_json::from_value::<ColumnId>(json!(raw)).ok())
        .filter(|id| board.column(*id).is_some());
    if let Some(id) = by_id {
        return Ok(id);
    }
    let named: Vec<ColumnId> = board.columns().iter().filter(|c| c.title() == reference).map(|c| c.id()).collect();
    match named.as_slice() {
        [one] => Ok(*one),
        [] => Err(Failure::new(format!(
            "{path}: there is no column \"{reference}\". Columns: {}.",
            board.columns().iter().map(|c| format!("{} ({})", c.id(), c.title())).collect::<Vec<_>>().join(", ")
        ))),
        _ => Err(Failure::new(format!("{path}: more than one column is called \"{reference}\"; use its id."))),
    }
}

/// A card by id (`card7`) or by exact label.
fn card(board: &Kanban, reference: &str, path: &str) -> Outcome<CardId> {
    let by_id = reference
        .strip_prefix("card")
        .and_then(|n| n.parse::<u64>().ok())
        .and_then(|raw| serde_json::from_value::<CardId>(json!(raw)).ok())
        .filter(|id| board.card(*id).is_some());
    if let Some(id) = by_id {
        return Ok(id);
    }
    let named: Vec<CardId> = board
        .columns()
        .iter()
        .flat_map(|c| c.cards())
        .filter(|card| card.label() == reference)
        .map(|card| card.id())
        .collect();
    match named.as_slice() {
        [one] => Ok(*one),
        [] => Err(Failure::new(format!("{path}: there is no card \"{reference}\" on this kanban."))),
        _ => Err(Failure::new(format!("{path}: more than one card says \"{reference}\"; use its id."))),
    }
}

fn slot(index: Option<i64>) -> Slot {
    index.map_or(Slot::Bottom, |i| Slot::Index(i as usize))
}

/// Applies an update's `kanban` object, in this order: `title`, `remove_cards`, `remove_columns`, `add_columns`,
/// `update_columns`, `add_cards`, `update_cards`.
pub fn edit(board: &mut Kanban, spec: &Obj<'_>) -> Outcome<()> {
    spec.allow(EDIT_FIELDS)?;
    let flow = |e: vellum_flow::FlowError| Failure::new(format!("{}: {e}.", spec.path()));
    if let Some(title) = spec.text("title", 200, false)? {
        board.set_title(title);
    }
    if let Some(cards) = spec.strings("remove_cards", 1, MAX_CARDS)? {
        for (i, reference) in cards.into_iter().enumerate() {
            let id = card(board, reference, &format!("{}[{i}]", spec.path_of("remove_cards")))?;
            board.remove_card(id).map_err(flow)?;
        }
    }
    if let Some(columns) = spec.strings("remove_columns", 1, MAX_COLUMNS)? {
        for (i, reference) in columns.into_iter().enumerate() {
            let id = column(board, reference, &format!("{}[{i}]", spec.path_of("remove_columns")))?;
            board.remove_column(id).map_err(flow)?;
        }
    }
    add_columns(board, spec, "add_columns")?;
    if let Some(updates) = spec.arr_len("update_columns", 1, MAX_COLUMNS)? {
        for (i, update) in updates.iter().enumerate() {
            let update = Obj::at(update, index_path(spec.path(), "update_columns", i))?;
            update.allow(&["column", "title", "wip_limit", "index"])?;
            let id = column(board, update.req_str("column")?, &update.path_of("column"))?;
            if let Some(title) = update.text("title", 200, true)? {
                board.rename_column(id, title).map_err(flow)?;
            }
            // `wip_limit: null` (or 0) removes the limit.
            if let Some(raw) = update.raw("wip_limit") {
                let limit = if raw.is_null() { None } else { update.int_in("wip_limit", 0, 1000)?.filter(|n| *n > 0) };
                board.set_wip_limit(id, limit.map(|n| n as usize)).map_err(flow)?;
            }
            if let Some(index) = update.int_in("index", 0, MAX_COLUMNS as i64)? {
                board.move_column(id, (index as usize).min(board.columns().len().saturating_sub(1))).map_err(flow)?;
            }
        }
    }
    if let Some(cards) = spec.arr_len("add_cards", 1, MAX_CARDS)? {
        for (i, entry) in cards.iter().enumerate() {
            let entry = Obj::at(entry, index_path(spec.path(), "add_cards", i))?;
            entry.allow(&["column", "label", "index"])?;
            let id = column(board, entry.req_str("column")?, &entry.path_of("column"))?;
            let label = entry.req_text("label", MAX_LABEL)?;
            if board.card_count() >= MAX_CARDS {
                return Err(Failure::new(format!("{}: a kanban can hold at most {MAX_CARDS} cards.", spec.path())));
            }
            board.insert_card(id, label, slot(entry.int_in("index", 0, MAX_CARDS as i64)?)).map_err(flow)?;
        }
    }
    if let Some(cards) = spec.arr_len("update_cards", 1, MAX_CARDS)? {
        for (i, entry) in cards.iter().enumerate() {
            let entry = Obj::at(entry, index_path(spec.path(), "update_cards", i))?;
            entry.allow(&["card", "label", "column", "index"])?;
            let id = card(board, entry.req_str("card")?, &entry.path_of("card"))?;
            if let Some(label) = entry.text("label", MAX_LABEL, true)? {
                board.set_card_label(id, label).map_err(flow)?;
            }
            let to = entry.str("column")?.map(|c| column(board, c, &entry.path_of("column"))).transpose()?;
            let index = entry.int_in("index", 0, MAX_CARDS as i64)?;
            if to.is_some() || index.is_some() {
                let target = match to {
                    Some(to) => to,
                    None => board.locate(id).map(|(c, _)| c).ok_or_else(|| Failure::new("The card vanished."))?,
                };
                board.move_card(id, target, slot(index)).map_err(flow)?;
            }
        }
    }
    Ok(())
}

pub fn summary(board: &Kanban) -> Value {
    json!({
        "title": board.title(),
        "columns": board.columns().iter().map(|column| {
            let mut out = json!({
                "id": column.id().to_string(),
                "title": column.title(),
                "cards": column.cards().iter().map(|card| json!({ "id": card.id().to_string(), "label": card.label() })).collect::<Vec<_>>(),
            });
            if let Some(limit) = column.wip_limit() {
                out["wip_limit"] = limit.into();
            }
            out
        }).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kanban_is_built_and_edited_by_ids_and_names() {
        let spec = json!({ "title": "Sprint", "columns": [
            { "title": "To do", "cards": ["a", "b"] },
            { "title": "Doing", "wip_limit": 2 },
            { "title": "Done" }
        ]});
        let mut board = build(&Obj::at(&spec, "items[0]").unwrap()).unwrap();
        let read = summary(&decode(&encode(&board)).unwrap());
        assert_eq!(read["columns"][0]["cards"][1]["label"], "b");
        assert_eq!(read["columns"][1]["wip_limit"], 2);
        let first_card = read["columns"][0]["cards"][0]["id"].as_str().unwrap().to_owned();

        let change = json!({
            // Columns are updated before cards are, so a card names its column by the new title.
            "update_cards": [{ "card": first_card, "column": "In progress" }, { "card": "b", "label": "B", "column": "Done", "index": 0 }],
            "add_cards": [{ "column": "To do", "label": "c" }],
            "update_columns": [{ "column": "Doing", "wip_limit": null, "title": "In progress" }],
            "add_columns": [{ "title": "Blocked", "index": 0 }]
        });
        edit(&mut board, &Obj::at(&change, "items[0].kanban").unwrap()).unwrap_or_else(|e| panic!("{}", e.message));
        let read = summary(&board);
        let titles: Vec<_> = read["columns"].as_array().unwrap().iter().map(|c| c["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["Blocked", "To do", "In progress", "Done"]);
        assert_eq!(read["columns"][2]["cards"][0]["label"], "a");
        assert!(read["columns"][2].get("wip_limit").is_none());
        assert_eq!(read["columns"][3]["cards"][0]["label"], "B");
        assert_eq!(read["columns"][1]["cards"][0]["label"], "c");

        let missing = json!({ "remove_cards": ["nope"] });
        let error = edit(&mut board, &Obj::at(&missing, "k").unwrap()).unwrap_err().message;
        assert!(error.contains("no card \"nope\""), "{error}");
    }

    #[test]
    fn a_bare_kanban_has_three_empty_columns_and_fits_its_box() {
        let spec = json!({});
        let board = build(&Obj::at(&spec, "i").unwrap()).unwrap();
        assert_eq!(board.columns().len(), 3);
        assert_eq!(natural_size(&board, None), (720.0, 235.0));
    }
}
