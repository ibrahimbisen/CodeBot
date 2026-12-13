//! The ten tools. Each takes the model's JSON arguments and answers in the CodeBot tool shape (see [`crate::answer`]).
//! Every edit goes through velmd's `/sync` ([`crate::live`]), so a board open in a Velm tab shows it at its next sync.

use std::collections::HashMap;

use base64::Engine;
use serde_json::{Map, Value, json};
use vellum_doc::ItemId;

use crate::answer::{self, Failure, Outcome};
use crate::args::{Obj, index_path};
use crate::edit;
use crate::endpoint;
use crate::flag;
use crate::geometry;
use crate::images::{self, Picture};
use crate::items;
use crate::layout::{self, Arrangement};
use crate::live::{BOARDS, no_such_board};
use crate::paths;
use crate::read;
use crate::velmd::Velmd;

pub const LIST_BOARDS: &str = "velm_list_boards";
pub const READ_BOARD: &str = "velm_read_board";
pub const OPEN_BOARD: &str = "velm_open_board";
pub const CREATE_BOARD: &str = "velm_create_board";
pub const ADD_ITEMS: &str = "velm_add_items";
pub const UPDATE_ITEMS: &str = "velm_update_items";
pub const DELETE_ITEMS: &str = "velm_delete_items";
pub const ARRANGE_ITEMS: &str = "velm_arrange_items";
pub const EXPORT_BOARD: &str = "velm_export_board";
pub const IMPORT_MIRO: &str = "velm_import_miro";

pub const TOOL_NAMES: [&str; 10] = [
    LIST_BOARDS,
    READ_BOARD,
    OPEN_BOARD,
    CREATE_BOARD,
    ADD_ITEMS,
    UPDATE_ITEMS,
    DELETE_ITEMS,
    ARRANGE_ITEMS,
    EXPORT_BOARD,
    IMPORT_MIRO,
];

pub use crate::flag::{OFF, UNSUPPORTED};

/// Runs one tool and answers it. Never panics on bad arguments; every failure is an answer the agent can read.
pub fn run(tool: &str, args: &Value) -> Value {
    if let Some(reason) = flag::off_reason() {
        return answer::failure(&Failure::new(reason));
    }
    run_unchecked(tool, args)
}

/// [`run`] without the flag check (tests, and hosts that check the flag themselves).
pub fn run_unchecked(tool: &str, args: &Value) -> Value {
    let result = match tool {
        LIST_BOARDS => list_boards(args),
        READ_BOARD => read_board(args),
        OPEN_BOARD => open_board(args),
        CREATE_BOARD => create_board(args),
        ADD_ITEMS => add_items(args),
        UPDATE_ITEMS => update_items(args),
        DELETE_ITEMS => delete_items(args),
        ARRANGE_ITEMS => arrange_items(args),
        EXPORT_BOARD => return export_board(args),
        IMPORT_MIRO => import_miro(args),
        _ => Err(Failure::new(format!("{tool} is not a Velm tool."))),
    };
    answer::answer(result)
}

fn connect() -> Outcome<Velmd> {
    let endpoint = endpoint::locate().map_err(Failure::new)?;
    Ok(Velmd::new(&endpoint))
}

/// A board named by its id or by its exact title (case is ignored when only one title matches that way).
fn resolve(velmd: &Velmd, wanted: &str) -> Outcome<(String, String)> {
    let wanted = wanted.trim();
    if BOARDS.knows(velmd, wanted) {
        return Ok((wanted.to_owned(), String::new()));
    }
    let rows = velmd.boards().map_err(|e| e.into_failure())?;
    if let Some(row) = rows.iter().find(|r| r.id == wanted) {
        return Ok((row.id.clone(), row.title.clone()));
    }
    let exact: Vec<_> = rows.iter().filter(|r| r.title == wanted).collect();
    let loose: Vec<_> = rows.iter().filter(|r| r.title.to_lowercase() == wanted.to_lowercase()).collect();
    match (exact.as_slice(), loose.as_slice()) {
        ([one], _) | ([], [one]) => Ok((one.id.clone(), one.title.clone())),
        ([_, _, ..], _) | ([], [_, _, ..]) => Err(Failure::new(format!(
            "More than one board is called \"{wanted}\": {}. Use the board's id.",
            exact.iter().chain(loose.iter()).map(|r| format!("{} ({})", r.title, r.id)).collect::<Vec<_>>().join(", ")
        ))),
        ([], []) => {
            let near: Vec<String> = rows
                .iter()
                .filter(|r| {
                    let (t, w) = (r.title.to_lowercase(), wanted.to_lowercase());
                    t.contains(&w) || w.contains(&t) || r.id.to_lowercase().contains(&w)
                })
                .take(5)
                .map(|r| format!("\"{}\" ({})", r.title, r.id))
                .collect();
            let hint = if near.is_empty() { String::new() } else { format!(" Close matches: {}.", near.join(", ")) };
            Err(Failure::new(format!(
                "There is no board with the id or title \"{wanted}\".{hint} Call velm_list_boards to see the boards."
            )))
        }
    }
}

fn board_arg<'a>(a: &Obj<'a>) -> Outcome<&'a str> {
    a.req_text("board", 1000)
}

fn board_json(id: &str, title: &str) -> Value {
    if title.is_empty() { json!({ "id": id }) } else { json!({ "id": id, "title": title }) }
}

/// `YYYY-MM-DDTHH:MM:SSZ` from milliseconds since 1970 (`None` for 0, a file with no date).
pub fn iso(ms: u64) -> Option<String> {
    if ms == 0 {
        return None;
    }
    let secs = (ms / 1000) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil-from-days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60))
}

fn list_boards(args: &Value) -> Outcome<Value> {
    let a = Obj::root(args)?;
    a.allow(&["query", "include_deleted", "limit"])?;
    let query = a.text("query", 200, false)?.map(str::to_lowercase);
    let deleted = a.bool("include_deleted")?.unwrap_or(false);
    let limit = a.int_in("limit", 1, 1000)?.unwrap_or(100) as usize;
    let velmd = connect()?;
    // The library adds folders, stars and the trash; an older velmd has only the plain list.
    let rows: Vec<Value> = match velmd.library() {
        Ok(library) => library["boards"].as_array().cloned().unwrap_or_default(),
        Err(error) if error.status() == Some(404) => velmd
            .boards()
            .map_err(|e| e.into_failure())?
            .into_iter()
            .map(|r| json!({ "id": r.id, "title": r.title, "items": r.items, "modified": r.modified }))
            .collect(),
        Err(error) => return Err(error.into_failure()),
    };
    let mut boards = Vec::new();
    let mut matched = 0usize;
    for row in &rows {
        let Some(id) = row["id"].as_str() else { continue };
        let title = row["title"].as_str().unwrap_or_default();
        let trashed = row["trashed"].as_u64();
        if trashed.is_some() && !deleted {
            continue;
        }
        if let Some(query) = &query
            && !title.to_lowercase().contains(query)
            && !id.to_lowercase().contains(query)
        {
            continue;
        }
        matched += 1;
        if boards.len() >= limit {
            continue;
        }
        let mut out = Map::new();
        out.insert("id".into(), json!(id));
        out.insert("title".into(), json!(title));
        out.insert("items".into(), json!(row["items"].as_u64().unwrap_or(0)));
        if let Some(modified) = iso(row["modified"].as_u64().unwrap_or(0)) {
            out.insert("modified".into(), json!(modified));
        }
        if let Some(folder) = row["space"].as_str() {
            out.insert("folder".into(), json!(folder));
        }
        if row["starred"].as_bool() == Some(true) {
            out.insert("starred".into(), json!(true));
        }
        if let Some(at) = trashed {
            out.insert("deleted".into(), json!(iso(at * 1000)));
        }
        boards.push(Value::Object(out));
    }
    let mut out = json!({ "boards": boards, "total": matched });
    if matched > boards.len() {
        out["note"] = json!(format!("Showing {} of {matched}. Narrow it with query, or raise limit.", boards.len()));
    }
    Ok(out)
}

fn create_board(args: &Value) -> Outcome<Value> {
    let a = Obj::root(args)?;
    a.allow(&["title"])?;
    let title = a.req_text("title", 200)?.trim();
    if title.is_empty() {
        return Err(Failure::new("title must not be empty."));
    }
    let velmd = connect()?;
    let (id, title) = velmd.create_board(title).map_err(|error| match error.status() {
        Some(400) => Failure::new(format!("Velm refused that title: {}.", reason(&error))),
        _ => error.into_failure(),
    })?;
    Ok(json!({
        "board": { "id": id, "title": title },
        "next": "Add items with velm_add_items. The board is in the Velm tab's board list.",
    }))
}

fn reason(error: &crate::velmd::CallError) -> String {
    match error {
        crate::velmd::CallError::Refused(r) => r.reason.clone(),
        crate::velmd::CallError::Unreachable(r) => r.clone(),
    }
}

/// The ids in `key`, each checked.
fn ids(a: &Obj<'_>, key: &str, min: usize, max: usize) -> Outcome<Option<Vec<ItemId>>> {
    let Some(list) = a.strings(key, min, max)? else { return Ok(None) };
    list.iter()
        .enumerate()
        .map(|(i, text)| items::item_id(text, &format!("{}[{i}]", a.path_of(key))))
        .collect::<Outcome<Vec<_>>>()
        .map(Some)
}

fn read_board(args: &Value) -> Outcome<Value> {
    let a = Obj::root(args)?;
    a.allow(&["board", "items", "frame", "types", "query", "offset", "limit"])?;
    let wanted = board_arg(&a)?;
    let mut filter = read::Filter { ids: ids(&a, "items", 1, 500)?, ..Default::default() };
    filter.frame = a.str("frame")?.map(|f| items::item_id(f, &a.path_of("frame"))).transpose()?;
    if let Some(types) = a.strings("types", 1, read::TYPES.len())? {
        let mut chosen = Vec::new();
        for (i, name) in types.iter().enumerate() {
            let name = name.trim().to_ascii_lowercase();
            let known = read::TYPES.iter().find(|t| **t == name).ok_or_else(|| {
                Failure::new(format!("types[{i}] must be one of {}.", read::TYPES.join(", ")))
            })?;
            chosen.push(*known);
        }
        filter.types = Some(chosen);
    }
    filter.query = a.text("query", 500, true)?.map(str::to_owned);
    let offset = a.int_in("offset", 0, 1_000_000)?.unwrap_or(0) as usize;
    let limit = a.int_in("limit", 1, 2000)?.unwrap_or(200) as usize;
    let full = filter.ids.is_some();

    let velmd = connect()?;
    let (id, mut title) = resolve(&velmd, wanted)?;
    let (out, _) = BOARDS.with_board(&velmd, &id, |board| {
        if let Some(frame) = filter.frame
            && !board.item(frame).is_ok_and(|i| matches!(i.kind, vellum_doc::ItemKind::Frame { .. }))
        {
            return Err(Failure::new(format!("frame: there is no frame {frame} on this board.")));
        }
        if title.is_empty() {
            title = board.title();
        }
        let (chosen, missing) = read::select(board, &filter);
        let total = chosen.len();
        let mut listed = Vec::new();
        let mut connectors = Vec::new();
        let mut budget = 200_000usize;
        let mut next = None;
        for (n, item) in chosen.iter().enumerate().skip(offset) {
            if n >= offset + limit || budget == 0 {
                next = Some(n);
                break;
            }
            let value = read::item(board, item, full);
            let size = value.to_string().len();
            if size > budget && !(listed.is_empty() && connectors.is_empty()) {
                next = Some(n);
                break;
            }
            budget = budget.saturating_sub(size);
            if matches!(item.kind, vellum_doc::ItemKind::Connector { .. }) {
                connectors.push(value);
            } else {
                listed.push(value);
            }
        }
        let mut out = Map::new();
        out.insert("board".into(), board_json(&id, &title));
        out.insert("items_total".into(), json!(board.item_count()));
        if filter.ids.is_some() || filter.frame.is_some() || filter.types.is_some() || filter.query.is_some() {
            out.insert("matched".into(), json!(total));
        }
        if let Some(bounds) = geometry::bounds(board, None) {
            out.insert(
                "bounds".into(),
                json!({
                    "left": geometry::round(bounds.left),
                    "top": geometry::round(bounds.top),
                    "right": geometry::round(bounds.right()),
                    "bottom": geometry::round(bounds.bottom()),
                }),
            );
        }
        out.insert("items".into(), json!(listed));
        out.insert("connectors".into(), json!(connectors));
        if !missing.is_empty() {
            out.insert("missing".into(), json!(missing));
        }
        if let Some(next) = next {
            out.insert("next_offset".into(), json!(next));
            out.insert("note".into(), json!(format!("More items follow. Call again with offset {next}.")));
        }
        Ok(Value::Object(out))
    })?;
    Ok(out)
}

/// Shows a board in the app's Velm tab (the app switches to the tab), like a board opened from the library.
fn open_board(args: &Value) -> Outcome<Value> {
    let a = Obj::root(args)?;
    a.allow(&["board"])?;
    let wanted = board_arg(&a)?;
    let velmd = connect()?;
    let (id, title) = resolve(&velmd, wanted)?;
    endpoint::show_board(&id).map_err(Failure::new)?;
    Ok(json!({
        "board": board_json(&id, &title),
        "shown": true,
        "note": "CodeBot shows this board in its Velm tab now.",
    }))
}

fn arrangement(a: &Obj<'_>) -> Outcome<Arrangement> {
    Ok(match a.obj("layout")? {
        Some(spec) => layout::read(&spec)?,
        None => Arrangement::default(),
    })
}

fn add_items(args: &Value) -> Outcome<Value> {
    let a = Obj::root(args)?;
    a.allow(&["board", "items", "layout"])?;
    let wanted = board_arg(&a)?;
    let list = a
        .arr_len("items", 1, items::MAX_ITEMS)?
        .ok_or_else(|| Failure::new("items is required: the items to add, at least one."))?;
    let drafts = items::read_all(list, "items")?;
    let arrangement = arrangement(&a)?;
    let velmd = connect()?;
    // Pictures are fetched before the board is touched: a slow download holds nothing.
    let count = drafts.iter().filter(|draft| matches!(draft.body, items::Body::Image(_))).count();
    let mut budget = images::Budget::new(count, "items")?;
    let mut pictures: HashMap<usize, Picture> = HashMap::new();
    for (i, draft) in drafts.iter().enumerate() {
        if let items::Body::Image(source) = &draft.body {
            pictures.insert(i, budget.load(source, &velmd, &draft.path)?);
        }
    }
    let (id, mut title) = resolve(&velmd, wanted)?;
    let (out, _) = BOARDS.with_board(&velmd, &id, |board| {
        let plan = items::plan(board, &drafts, &pictures, &arrangement)?;
        let made = items::create(board, &drafts, &pictures, &plan)?;
        // The pictures go up after the edit is known to be good and before it is sent, so no tab ever sees an
        // image whose picture is not there yet.
        images::upload(&velmd, &pictures.values().collect::<Vec<_>>())?;
        if title.is_empty() {
            title = board.title();
        }
        let mut out = json!({ "board": board_json(&id, &title), "added": items::report(board, &drafts, &made) });
        if !plan.grown.is_empty() {
            let grown: std::collections::BTreeSet<String> = plan.grown.iter().map(|(frame, _)| frame.to_string()).collect();
            out["frames_grown"] = json!(grown);
        }
        Ok(out)
    })?;
    Ok(out)
}

fn update_items(args: &Value) -> Outcome<Value> {
    let a = Obj::root(args)?;
    a.allow(&["board", "items"])?;
    let wanted = board_arg(&a)?;
    let list = a
        .arr_len("items", 1, edit::MAX_CHANGES)?
        .ok_or_else(|| Failure::new("items is required: one change per item, each with the item's id."))?;
    let changes = list
        .iter()
        .enumerate()
        .map(|(i, value)| edit::read_change(Obj::at(value, index_path("", "items", i))?))
        .collect::<Outcome<Vec<_>>>()?;
    let velmd = connect()?;
    let (id, mut title) = resolve(&velmd, wanted)?;
    // New pictures are fetched before the board is changed, as in velm_add_items. Which `url` is a picture (on an
    // image) and which a web address (on a link card) only the board knows, so it is asked first.
    let mut pictures: HashMap<usize, Picture> = HashMap::new();
    if changes.iter().any(edit::names_a_picture) {
        let (sources, _) = BOARDS.with_board(&velmd, &id, |board| edit::picture_sources(board, &changes))?;
        let mut budget = images::Budget::new(sources.len(), "items")?;
        for (i, source, field) in sources {
            pictures.insert(i, budget.load(&source, &velmd, &field)?);
        }
    }
    let (out, _) = BOARDS.with_board(&velmd, &id, |board| {
        let mut updated = Vec::with_capacity(changes.len());
        for (i, change) in changes.iter().enumerate() {
            let did = edit::apply(board, change, pictures.get(&i))?;
            let mut line = Map::new();
            line.insert("id".into(), json!(change.id.to_string()));
            if let Ok(item) = board.item(change.id)
                && !matches!(item.kind, vellum_doc::ItemKind::Connector { .. })
            {
                let (w, h) = item.placement.scaled_size();
                line.insert("x".into(), json!(geometry::round(item.placement.x)));
                line.insert("y".into(), json!(geometry::round(item.placement.y)));
                line.insert("width".into(), json!(geometry::round(w)));
                line.insert("height".into(), json!(geometry::round(h)));
            }
            if let Some(frame) = edit::filed(did.refiled) {
                line.insert("frame".into(), frame);
            }
            if did.grew {
                line.insert("grew".into(), json!(true));
            }
            updated.push(Value::Object(line));
        }
        images::upload(&velmd, &pictures.values().collect::<Vec<_>>())?;
        if title.is_empty() {
            title = board.title();
        }
        Ok(json!({ "board": board_json(&id, &title), "updated": updated }))
    })?;
    Ok(out)
}

fn delete_items(args: &Value) -> Outcome<Value> {
    let a = Obj::root(args)?;
    a.allow(&["board", "items", "delete_connectors"])?;
    let wanted = board_arg(&a)?;
    let doomed = ids(&a, "items", 1, edit::MAX_DELETE)?
        .ok_or_else(|| Failure::new("items is required: the ids of the items to delete."))?;
    let connectors = a.bool("delete_connectors")?.unwrap_or(true);
    let velmd = connect()?;
    let (id, mut title) = resolve(&velmd, wanted)?;
    let (out, _) = BOARDS.with_board(&velmd, &id, |board| {
        let done = edit::delete(board, &doomed, connectors)?;
        if done.removed == 0 {
            let mut why = Vec::new();
            if !done.missing.is_empty() {
                why.push(format!("not on this board: {}", done.missing.join(", ")));
            }
            if !done.locked.is_empty() {
                why.push(format!(
                    "locked: {} (unlock with velm_update_items and \"locked\": false, if the user asked for this)",
                    done.locked.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
                ));
            }
            return Err(Failure::new(format!("Nothing was deleted. {}.", why.join("; "))));
        }
        if title.is_empty() {
            title = board.title();
        }
        let mut out = json!({
            "board": board_json(&id, &title),
            "deleted": done.removed,
            "items": done.asked.iter().map(ToString::to_string).collect::<Vec<_>>(),
        });
        if !done.connectors.is_empty() {
            out["connectors"] = json!(done.connectors.iter().map(ToString::to_string).collect::<Vec<_>>());
        }
        if !done.locked.is_empty() {
            out["skipped_locked"] = json!(done.locked.iter().map(ToString::to_string).collect::<Vec<_>>());
        }
        if !done.missing.is_empty() {
            out["missing"] = json!(done.missing);
        }
        Ok(out)
    })?;
    Ok(out)
}

fn arrange_items(args: &Value) -> Outcome<Value> {
    let a = Obj::root(args)?;
    a.allow(&["board", "items", "frame", "layout"])?;
    let wanted = board_arg(&a)?;
    let chosen = ids(&a, "items", 1, 1000)?;
    let frame = a.str("frame")?.map(|f| items::item_id(f, &a.path_of("frame"))).transpose()?;
    if chosen.is_none() && frame.is_none() {
        return Err(Failure::new("Give items (the ids to arrange), frame (arrange what is on it), or both."));
    }
    let arrangement = arrangement(&a)?;
    let velmd = connect()?;
    let (id, mut title) = resolve(&velmd, wanted)?;
    let (out, _) = BOARDS.with_board(&velmd, &id, |board| {
        let list = match &chosen {
            Some(list) => list.clone(),
            None => {
                let frame = frame.unwrap_or_else(|| unreachable!("checked above"));
                if !board.contains(frame) {
                    return Err(items::no_item(frame, "frame"));
                }
                board
                    .children(Some(frame))
                    .into_iter()
                    .filter(|c| {
                        board.item(*c).is_ok_and(|i| {
                            !matches!(i.kind, vellum_doc::ItemKind::Connector { .. }) && !i.style.locked
                        })
                    })
                    .collect()
            }
        };
        if list.is_empty() {
            return Err(Failure::new("frame: there is nothing on that frame to arrange."));
        }
        let filed = edit::arrange(board, &list, &arrangement, frame)?;
        if title.is_empty() {
            title = board.title();
        }
        let arranged: Vec<Value> = filed
            .iter()
            .map(|(item, refiled)| {
                let mut line = json!({ "id": item.to_string() });
                if let Ok(found) = board.item(*item) {
                    line["x"] = json!(geometry::round(found.placement.x));
                    line["y"] = json!(geometry::round(found.placement.y));
                }
                if let Some(frame) = edit::filed(*refiled) {
                    line["frame"] = frame;
                }
                line
            })
            .collect();
        Ok(json!({ "board": board_json(&id, &title), "arranged": arranged }))
    })?;
    Ok(out)
}

const EXPORT_FORMATS: &[&str] = &["png", "svg", "pdf"];
/// The longest edge of a PNG handed to the model; the saved file keeps full size.
const VIEW_EDGE: u32 = 2000;
const INLINE_SVG: usize = 200_000;

pub const EXPORT_MISSING: &str = "This Velm build cannot export boards yet (velmd has no export route). Use \
     velm_read_board to see what is on the board, or export from the Velm tab's Board menu.";

fn export_board(args: &Value) -> Value {
    match export(args) {
        Ok(answer) => answer,
        Err(failure) => answer::failure(&failure),
    }
}

fn export(args: &Value) -> Outcome<Value> {
    let a = Obj::root(args)?;
    a.allow(&["board", "format", "frame", "scale", "save_to"])?;
    let wanted = board_arg(&a)?;
    let format = a.choice("format", EXPORT_FORMATS)?.unwrap_or("png");
    let frame = a.str("frame")?.map(|f| items::item_id(f, &a.path_of("frame"))).transpose()?;
    let scale = a.num_in("scale", 0.25, 4.0)?;
    if scale.is_some() && format != "png" {
        return Err(Failure::new("scale applies only to png."));
    }
    let data_dir = endpoint::data_dir();
    let save_to =
        a.text("save_to", 4096, true)?.map(|text| paths::new_file(text, "save_to", data_dir.as_deref())).transpose()?;
    if save_to.is_none() && format == "pdf" {
        return Err(Failure::new("A pdf export needs save_to: an absolute path for the file."));
    }
    let velmd = connect()?;
    let (id, title) = resolve(&velmd, wanted)?;
    let frame_text = frame.map(|f| f.to_string());
    let (bytes, _) = velmd.export(&id, format, frame_text.as_deref(), scale).map_err(|error| match error.status() {
        Some(404) if reason(&error).starts_with("no such board") => no_such_board(&id),
        Some(404) if reason(&error).starts_with("no such frame") => {
            Failure::new(format!("frame: there is no frame {} on this board.", frame_text.clone().unwrap_or_default()))
        }
        Some(404) if reason(&error).starts_with("that board holds no snapshot") => Failure::new(format!(
            "Board \"{title}\" has nothing to export yet: velmd holds no saved copy of it. Add items, then export."
        )),
        Some(404 | 405 | 501) => Failure::new(EXPORT_MISSING),
        Some(409) if reason(&error).contains("no frames") => Failure::new(
            "A pdf is one page per frame, and this board has no frames. Export png or svg, or put the items in a \
             frame (velm_add_items, then velm_arrange_items with frame) and export again.",
        ),
        Some(409) if frame_text.is_some() => {
            Failure::new("There is nothing to export in that frame: it is empty, or everything in it is hidden.")
        }
        Some(409) => Failure::new("There is nothing to export on this board: it is empty, or everything on it is hidden."),
        _ => error.into_failure(),
    })?;
    let mut info = json!({ "board": board_json(&id, &title), "format": format, "bytes": bytes.len() });
    if let Some(frame) = &frame_text {
        info["frame"] = json!(frame);
    }
    if let Some(path) = &save_to {
        save_new(path, &bytes)?;
        info["saved_to"] = json!(path.display().to_string());
    }
    let mut content = vec![];
    match format {
        "png" => {
            let (view, width, height) = viewable_png(&bytes)?;
            info["width"] = json!(width);
            info["height"] = json!(height);
            content.push(json!({ "type": "inputText", "text": info.to_string() }));
            content.push(json!({
                "type": "inputImage",
                "imageUrl": format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(view)),
            }));
        }
        "svg" if save_to.is_none() => {
            if bytes.len() > INLINE_SVG {
                return Err(Failure::new(format!(
                    "The SVG is {} KB, too large to read here. Give save_to to write it to a file.",
                    bytes.len() / 1024
                )));
            }
            info["svg"] = json!(String::from_utf8_lossy(&bytes));
            content.push(json!({ "type": "inputText", "text": info.to_string() }));
        }
        _ => content.push(json!({ "type": "inputText", "text": info.to_string() })),
    }
    Ok(json!({ "success": true, "contentItems": content }))
}

/// Writes `bytes` to the new file `path`, which must not exist yet (also not by the time it is made). A file that
/// could not be written whole is removed again, so a failed export leaves nothing behind.
fn save_new(path: &std::path::Path, bytes: &[u8]) -> Outcome<()> {
    let failed = |e: std::io::Error| Failure::new(format!("save_to: {} could not be written ({e}).", path.display()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(failed)?;
    let written = std::io::Write::write_all(&mut file, bytes).and_then(|()| file.sync_all());
    drop(file);
    written.map_err(|e| {
        let _ = std::fs::remove_file(path);
        failed(e)
    })
}

/// A PNG small enough to hand to the model (long edge at most [`VIEW_EDGE`]), and the full size.
pub fn viewable_png(bytes: &[u8]) -> Outcome<(Vec<u8>, u32, u32)> {
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map_err(|e| Failure::new(format!("Velm sent an export that is not a PNG ({e}).")))?;
    let (width, height) = (image.width(), image.height());
    if width.max(height) <= VIEW_EDGE {
        return Ok((bytes.to_vec(), width, height));
    }
    let small = image.thumbnail(VIEW_EDGE, VIEW_EDGE);
    let mut out = Vec::new();
    small
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| Failure::new(format!("The export could not be resized ({e}).")))?;
    Ok((out, width, height))
}

fn import_miro(args: &Value) -> Outcome<Value> {
    let a = Obj::root(args)?;
    a.allow(&["html", "path", "title"])?;
    let html = match (a.text("html", 0, true)?, a.text("path", 4096, true)?) {
        (Some(_), Some(_)) => return Err(Failure::new("Give html or path, not both.")),
        (Some(html), None) => html.to_owned(),
        (None, Some(path)) => {
            if !std::path::Path::new(path).is_absolute() {
                return Err(Failure::new("path must be an absolute path."));
            }
            let size = std::fs::metadata(path).map_err(|e| Failure::new(format!("path: {path} cannot be read ({e}).")))?.len();
            if size > crate::velmd::MAX_SYNC_BODY as u64 {
                return Err(Failure::new(format!("path: {path} is larger than 8 MB, which is Velm's limit for a paste.")));
            }
            std::fs::read_to_string(path).map_err(|e| Failure::new(format!("path: {path} cannot be read as text ({e}).")))?
        }
        (None, None) => {
            return Err(Failure::new(
                "Give html (what Miro put on the clipboard when the user copied the board) or path (a file that holds it).",
            ));
        }
    };
    // velmd takes at most 8 MiB of paste (its sync cap), counted in bytes: refused here before anything is sent.
    if html.len() > crate::velmd::MAX_SYNC_BODY {
        return Err(Failure::new(format!(
            "That Miro paste is {:.1} MB, larger than 8 MB, which is Velm's limit. Copy fewer items at a time.",
            html.len() as f64 / (1024.0 * 1024.0)
        )));
    }
    let title = a.text("title", 120, true)?;
    let velmd = connect()?;
    let made = velmd.import_miro(title, &html).map_err(|error| match error.status() {
        Some(400 | 422) => Failure::new(format!("Velm could not read that Miro paste: {}.", reason(&error))),
        Some(413) => Failure::new("That Miro paste is larger than 8 MB, Velm's limit. Copy fewer items at a time."),
        _ => error.into_failure(),
    })?;
    let mut out = json!({
        "board": { "id": made["id"], "title": made["title"] },
        "items": made["items"],
    });
    for (from, to) in [("degraded", "degraded"), ("assets_recovered", "pictures_recovered"), ("missing_assets", "pictures_missing")] {
        if let Some(value) = made.get(from).filter(|v| !v.is_null()) {
            out[to] = value.clone();
        }
    }
    out["next"] = json!("Read it with velm_read_board. It is in the Velm tab's board list.");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_dates_are_utc() {
        assert_eq!(iso(0), None);
        assert_eq!(iso(1_785_544_454_000).as_deref(), Some("2026-08-01T00:34:14Z"));
        assert_eq!(iso(951_782_400_000).as_deref(), Some("2000-02-29T00:00:00Z"));
    }

    #[test]
    fn an_unknown_tool_and_bad_arguments_answer_in_the_tool_shape() {
        let answer = run_unchecked("velm_nope", &json!({}));
        assert_eq!(answer["success"], false);
        assert!(answer::answer_text(&answer).contains("velm_nope is not a Velm tool"));
        let answer = run_unchecked(ADD_ITEMS, &json!({ "board": "b", "items": [] }));
        assert!(answer::answer_text(&answer).contains("items must not be empty"), "{answer}");
        let answer = run_unchecked(READ_BOARD, &json!("x"));
        assert!(answer::answer_text(&answer).contains("must be a JSON object"));
    }

    #[test]
    fn a_big_png_is_shrunk_for_viewing_only() {
        let mut bytes = Vec::new();
        image::RgbaImage::new(4000, 1000)
            .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        let (view, width, height) = viewable_png(&bytes).unwrap();
        assert_eq!((width, height), (4000, 1000));
        let small = image::load_from_memory(&view).unwrap();
        assert_eq!((small.width(), small.height()), (2000, 500));
    }
}
