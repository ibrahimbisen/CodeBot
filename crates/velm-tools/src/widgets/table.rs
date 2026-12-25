//! Tables: a `vellum_table::Table` stored as a serde_json token (`crates/vellum-app/src/table.rs`).

use serde_json::{Value, json};
use vellum_table::{CellRef, Fit, Insets, Intrinsic, Measure, MeasureCache, Point, Sizing, Table};

use crate::answer::{Failure, Outcome};
use crate::args::{Obj, index_path};
use crate::measure::{Cells, LEADING};

pub const MAX_ROWS: usize = 500;
pub const MAX_COLUMNS: usize = 50;
const MAX_CELL: usize = 5000;

const WORDS: f64 = 14.0;
const PADDING: (f64, f64) = (16.0, 12.0);
const ROW: f64 = 48.0;
const COLUMN: (f64, f64) = (160.0, 320.0);
const WIDEST: f64 = 2400.0;

/// The fields a table item takes when it is made.
pub const ADD_FIELDS: &[&str] = &["rows", "row_count", "column_count", "header_rows", "header_columns"];

pub fn encode(table: &Table) -> String {
    serde_json::to_string(table).unwrap_or_default()
}

/// A stored token. Unlike the app (which draws an unreadable one as an empty 3 × 3), an edit refuses it, so an
/// agent never overwrites a table it could not read.
pub fn decode(token: &str) -> Option<Table> {
    serde_json::from_str(token).ok()
}

fn cell_text(value: &Value, path: &str) -> Outcome<String> {
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        _ => return Err(Failure::new(format!("{path} must be text, a number, true, false or null."))),
    };
    if text.chars().count() > MAX_CELL {
        return Err(Failure::new(format!("{path} must be at most {MAX_CELL} characters.")));
    }
    Ok(text)
}

/// `rows`: an array of rows, each an array of cells.
fn rows_of(spec: &Obj<'_>, key: &str) -> Outcome<Option<Vec<Vec<String>>>> {
    let Some(rows) = spec.arr_len(key, 1, MAX_ROWS)? else { return Ok(None) };
    let mut out = Vec::with_capacity(rows.len());
    for (r, row) in rows.iter().enumerate() {
        let path = index_path(spec.path(), key, r);
        let Value::Array(cells) = row else {
            return Err(Failure::new(format!("{path} must be an array of cells.")));
        };
        if cells.len() > MAX_COLUMNS {
            return Err(Failure::new(format!("{path} can hold at most {MAX_COLUMNS} cells.")));
        }
        out.push(cells.iter().enumerate().map(|(c, cell)| cell_text(cell, &format!("{path}[{c}]"))).collect::<Outcome<Vec<_>>>()?);
    }
    Ok(Some(out))
}

fn filled(rows: &[Vec<String>]) -> Outcome<Table> {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
    let mut table = Table::new(rows.len().max(1), columns);
    for (r, row) in rows.iter().enumerate() {
        for (c, text) in row.iter().enumerate() {
            if !text.is_empty() {
                table.set_content(CellRef::new(r, c), text.as_str()).map_err(|e| Failure::new(e.to_string()))?;
            }
        }
    }
    Ok(table)
}

fn headers(table: &mut Table, spec: &Obj<'_>, default_rows: Option<usize>) -> Outcome<()> {
    let rows = spec.int_in("header_rows", 0, MAX_ROWS as i64)?.map(|n| n as usize).or(default_rows);
    if let Some(rows) = rows {
        if rows > table.row_count() {
            return Err(Failure::new(format!(
                "{} is {rows}, but the table has {} rows.",
                spec.path_of("header_rows"),
                table.row_count()
            )));
        }
        table.set_header_rows(rows);
    }
    if let Some(columns) = spec.int_in("header_columns", 0, MAX_COLUMNS as i64)? {
        let columns = columns as usize;
        if columns > table.column_count() {
            return Err(Failure::new(format!(
                "{} is {columns}, but the table has {} columns.",
                spec.path_of("header_columns"),
                table.column_count()
            )));
        }
        table.set_header_columns(columns);
    }
    Ok(())
}

/// A new table from an item spec: `rows`, or an empty `row_count` × `column_count` (3 × 3 by default, Miro's insert).
/// One header row by default, like the app's table tool.
pub fn build(spec: &Obj<'_>) -> Outcome<Table> {
    let mut table = match rows_of(spec, "rows")? {
        Some(rows) => {
            if spec.has("row_count") || spec.has("column_count") {
                return Err(Failure::new(format!(
                    "{}: give rows, or row_count and column_count, not both.",
                    spec.path()
                )));
            }
            filled(&rows)?
        }
        None => {
            let rows = spec.int_in("row_count", 1, MAX_ROWS as i64)?.unwrap_or(3) as usize;
            let columns = spec.int_in("column_count", 1, MAX_COLUMNS as i64)?.unwrap_or(3) as usize;
            Table::new(rows, columns)
        }
    };
    let header = 1.min(table.row_count());
    headers(&mut table, spec, Some(header))?;
    Ok(table)
}

fn dressed(table: &Table) -> Table {
    let mut out = table.clone();
    let cell = &mut out.style_mut().cell;
    cell.padding = Insets::symmetric(PADDING.1, PADDING.0);
    cell.text.font_size = WORDS;
    out
}

fn widest(table: &Table, col: usize, of: impl Fn(Intrinsic) -> f64) -> f64 {
    let cells = (0..table.row_count()).map(|row| CellRef::new(row, col)).filter_map(|at| table.cell(at).map(|cell| (at, cell)));
    cells
        .filter(|(_, cell)| cell.span().cols == 1)
        .map(|(at, cell)| of(Cells.intrinsic(cell.content(), &table.resolved_style(at).text)))
        .fold(0.0, f64::max)
        + PADDING.0 * 2.0
}

fn own_width(table: &Table) -> f64 {
    let columns = (0..table.column_count()).map(|col| widest(table, col, |words| words.max_content).clamp(COLUMN.0, COLUMN.1));
    columns.sum::<f64>().clamp(COLUMN.0 * 2.0, WIDEST).round()
}

fn keep_words_whole(table: &mut Table, width: f64) {
    let columns: Vec<Sizing> = table.columns().iter().map(|column| column.sizing).collect();
    let most = if columns.len() > 1 { width / 2.0 } else { width };
    let needs: Vec<f64> = (0..columns.len()).map(|col| widest(table, col, |words| words.min_content).min(most)).collect();
    let (mut held, mut wanted) = (0.0, 0.0);
    for (sizing, need) in columns.iter().zip(&needs) {
        if sizing.is_auto() { wanted += need.max(sizing.floor()) } else { held += sizing.floor() }
    }
    let part = if wanted > 0.0 { ((width - held) / wanted).clamp(0.0, 1.0) } else { 0.0 };
    for (col, (sizing, need)) in columns.into_iter().zip(needs).enumerate() {
        if let Sizing::Auto { min, max } = sizing {
            let _ = table.set_column_sizing(col, Sizing::Auto { min: min.max(need * part), max });
        }
    }
}

pub fn natural_size(table: &Table, wide: Option<f64>) -> (f64, f64) {
    let mut table = dressed(table);
    let width = wide.unwrap_or_else(|| own_width(&table));
    keep_words_whole(&mut table, width);
    let laid = table.layout(&mut Cells, &mut MeasureCache::default(), Fit::Width(width), Point::ORIGIN);
    let air = ROW - (WORDS * LEADING + PADDING.1 * 2.0);
    (width, (laid.size.height + air * table.row_count() as f64).round())
}

/// The fields of an update's `table` object.
pub const EDIT_FIELDS: &[&str] =
    &["rows", "set_cells", "add_rows", "remove_rows", "add_columns", "remove_columns", "header_rows", "header_columns"];

/// Applies an update's `table` object: `rows` (replace everything), then `remove_rows`, `remove_columns`,
/// `add_rows`, `add_columns`, `set_cells`, and the header counts.
pub fn edit(table: &mut Table, spec: &Obj<'_>) -> Outcome<()> {
    spec.allow(EDIT_FIELDS)?;
    let error = |e: vellum_table::TableError| Failure::new(format!("{}: {e}.", spec.path()));
    if let Some(rows) = rows_of(spec, "rows")? {
        let header_rows = table.header_rows().min(rows.len());
        let header_columns = table.header_columns();
        *table = filled(&rows)?;
        table.set_header_rows(header_rows);
        table.set_header_columns(header_columns.min(table.column_count()));
    }
    let indices = |key: &str, count: usize| -> Outcome<Vec<usize>> {
        let Some(list) = spec.arr_len(key, 1, MAX_ROWS)? else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        for (i, value) in list.iter().enumerate() {
            let index = value.as_u64().filter(|n| (*n as usize) < count).ok_or_else(|| {
                Failure::new(format!("{}[{i}] must be an index from 0 to {}.", spec.path_of(key), count.saturating_sub(1)))
            })?;
            out.push(index as usize);
        }
        out.sort_unstable();
        out.dedup();
        Ok(out)
    };
    let remove_rows = indices("remove_rows", table.row_count())?;
    if !remove_rows.is_empty() && remove_rows.len() >= table.row_count() {
        return Err(Failure::new(format!("{}: a table keeps at least one row; delete the item instead.", spec.path())));
    }
    for index in remove_rows.into_iter().rev() {
        table.remove_row(index).map_err(error)?;
    }
    let remove_columns = indices("remove_columns", table.column_count())?;
    if !remove_columns.is_empty() && remove_columns.len() >= table.column_count() {
        return Err(Failure::new(format!(
            "{}: a table keeps at least one column; delete the item instead.",
            spec.path()
        )));
    }
    for index in remove_columns.into_iter().rev() {
        table.remove_column(index).map_err(error)?;
    }
    for (key, rows) in [("add_rows", true), ("add_columns", false)] {
        let Some(list) = spec.arr_len(key, 1, MAX_ROWS)? else { continue };
        for (i, entry) in list.iter().enumerate() {
            let entry = Obj::at(entry, index_path(spec.path(), key, i))?;
            entry.allow(&["at", "cells"])?;
            let count = if rows { table.row_count() } else { table.column_count() };
            let at = entry.int_in("at", 0, count as i64)?.map_or(count, |n| n as usize);
            if rows {
                if table.row_count() >= MAX_ROWS {
                    return Err(Failure::new(format!("{}: a table can have at most {MAX_ROWS} rows.", spec.path())));
                }
                table.insert_row(at).map_err(error)?;
            } else {
                if table.column_count() >= MAX_COLUMNS {
                    return Err(Failure::new(format!(
                        "{}: a table can have at most {MAX_COLUMNS} columns.",
                        spec.path()
                    )));
                }
                table.insert_column(at).map_err(error)?;
            }
            if let Some(cells) = entry.arr("cells")? {
                for (k, cell) in cells.iter().enumerate() {
                    let text = cell_text(cell, &format!("{}[{k}]", entry.path_of("cells")))?;
                    let at = if rows { CellRef::new(at, k) } else { CellRef::new(k, at) };
                    if at.row >= table.row_count() || at.col >= table.column_count() {
                        return Err(Failure::new(format!(
                            "{} has more cells than the table has {}.",
                            entry.path_of("cells"),
                            if rows { "columns" } else { "rows" }
                        )));
                    }
                    table.set_content(at, text.as_str()).map_err(error)?;
                }
            }
        }
    }
    if let Some(cells) = spec.arr_len("set_cells", 1, MAX_ROWS * MAX_COLUMNS)? {
        for (i, cell) in cells.iter().enumerate() {
            let cell = Obj::at(cell, index_path(spec.path(), "set_cells", i))?;
            cell.allow(&["row", "column", "text"])?;
            let row = cell.int_in("row", 0, MAX_ROWS as i64)?.ok_or_else(|| Failure::new(format!("{} is required.", cell.path_of("row"))))? as usize;
            let column = cell.int_in("column", 0, MAX_COLUMNS as i64)?.ok_or_else(|| Failure::new(format!("{} is required.", cell.path_of("column"))))? as usize;
            if row >= table.row_count() || column >= table.column_count() {
                return Err(Failure::new(format!(
                    "{} is outside the table, which has {} rows and {} columns (indices start at 0).",
                    cell.path(),
                    table.row_count(),
                    table.column_count()
                )));
            }
            let text = cell_text(cell.get("text").unwrap_or(&Value::Null), &cell.path_of("text"))?;
            // A merged cell is written through its anchor, which is the cell a reader sees.
            let anchor = table.anchor_at(CellRef::new(row, column)).unwrap_or(CellRef::new(row, column));
            table.set_content(anchor, text.as_str()).map_err(error)?;
        }
    }
    headers(table, spec, None)
}

/// What a reader sees: every row as an array of cell texts (a merged cell's text at its anchor, `""` in the cells
/// it covers), and the header counts.
pub fn summary(table: &Table) -> Value {
    let rows: Vec<Vec<String>> = (0..table.row_count())
        .map(|r| {
            (0..table.column_count())
                .map(|c| match table.cell_at(CellRef::new(r, c)) {
                    Some((anchor, cell)) if anchor == CellRef::new(r, c) => cell.content().to_plain(),
                    _ => String::new(),
                })
                .collect()
        })
        .collect();
    json!({ "rows": rows, "header_rows": table.header_rows(), "header_columns": table.header_columns() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(value: &Value) -> Obj<'_> {
        Obj::at(value, "items[0]").unwrap()
    }

    #[test]
    fn rows_make_a_table_with_one_header_row() {
        let spec = json!({ "rows": [["Part", "Qty"], ["Hose", 2], [true]] });
        let table = build(&obj(&spec)).unwrap();
        assert_eq!((table.row_count(), table.column_count(), table.header_rows()), (3, 2, 1));
        let back = decode(&encode(&table)).unwrap();
        assert_eq!(summary(&back)["rows"], json!([["Part", "Qty"], ["Hose", "2"], ["true", ""]]));
    }

    #[test]
    fn edits_apply_in_order() {
        let spec = json!({ "rows": [["a", "b"], ["c", "d"]] });
        let mut table = build(&obj(&spec)).unwrap();
        let edit_spec = json!({
            "remove_rows": [1],
            "add_rows": [{ "cells": ["e", "f"] }, { "at": 0, "cells": ["top"] }],
            "add_columns": [{ "cells": ["x", "y", "z"] }],
            "set_cells": [{ "row": 2, "column": 0, "text": "E" }],
            "header_rows": 0
        });
        edit(&mut table, &Obj::at(&edit_spec, "items[0].table").unwrap()).unwrap();
        assert_eq!(summary(&table)["rows"], json!([["top", "", "x"], ["a", "b", "y"], ["E", "f", "z"]]));
        assert_eq!(table.header_rows(), 0);
    }

    #[test]
    fn bad_edits_say_where() {
        let spec = json!({ "rows": [["a"]] });
        let mut table = build(&obj(&spec)).unwrap();
        let bad = json!({ "set_cells": [{ "row": 4, "column": 0, "text": "x" }] });
        let error = edit(&mut table, &Obj::at(&bad, "items[0].table").unwrap()).unwrap_err().message;
        assert!(error.starts_with("items[0].table.set_cells[0] is outside the table"), "{error}");
        let last = json!({ "remove_rows": [0] });
        assert!(edit(&mut table, &Obj::at(&last, "t").unwrap()).is_err());
    }
}
