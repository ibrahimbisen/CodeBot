//! Port of the transcript scan of `src/backend/claude-history.ts` (`claudeHistoryReader`): the SQLite-indexed
//! incremental reader of `<config>/projects/<project>/<thread>.jsonl` that sends turn fragments, newest turn first.
//!
//! [`scan_claude_history`] is blocking (run it on a blocking thread). The index is the same file as Electron's
//! (`<tmpdir>/codebot-claude-history/<thread>.sqlite`, same schema and rows), so both apps can read one index; a file
//! written by the other app may only be read again from the start (its `mtime_ms` text can differ).
//!
//! Differences that stay:
//! - Lines that are not UTF-8: Electron decodes the stream first and counts the bytes of the decoded text, so the
//!   offsets after such a line differ from the file; here offsets are the file's bytes.
//! - `dev` and `ino` of the file identity are 0 on Windows (Rust has no stable file index there).
//! - The tool name of a `mcp__codebot__tool_call` comes from the caller ([`ScanOptions::tool_name`];
//!   `codebot_runtime::tool_catalog::claude_bridged_tool_name` in the app).
//!
//! Checked against `tests/fixtures/history-scan.json` (recorder `tests/ts/record-history-scan.ts`).
use crate::history::{
    claude_task_turn_id, is_claude_compaction_summary, is_claude_interrupt_marker, is_claude_local_command,
    is_claude_task_notification, is_no_response_placeholder, message_has_tool_result, message_text, message_thinking,
    message_tool_results, text_before_thinking,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

const SCHEMA: &str = "
  CREATE TABLE IF NOT EXISTS entries (
    seq INTEGER PRIMARY KEY,
    uuid TEXT NOT NULL UNIQUE,
    type TEXT NOT NULL,
    offset INTEGER NOT NULL,
    length INTEGER NOT NULL,
    parent_uuid TEXT,
    timestamp TEXT,
    session_id TEXT,
    parent_tool_use_id TEXT,
    parent_agent_id TEXT,
    is_sidechain INTEGER NOT NULL,
    is_meta INTEGER NOT NULL,
    team_name TEXT,
    subtype TEXT,
    compact_metadata TEXT,
    visible_user INTEGER NOT NULL
  );
  CREATE INDEX IF NOT EXISTS entries_parent ON entries(parent_uuid);
  CREATE INDEX IF NOT EXISTS entries_type_seq ON entries(type, visible_user, seq);
  CREATE TABLE IF NOT EXISTS selected (seq INTEGER PRIMARY KEY);
  CREATE TABLE IF NOT EXISTS history_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
  CREATE TABLE IF NOT EXISTS turn_metadata (
    turn_id TEXT PRIMARY KEY,
    start_seq INTEGER NOT NULL,
    end_seq INTEGER NOT NULL,
    timestamp TEXT,
    final_answer_uuid TEXT
  );
";
const MAX_TRANSCRIPT_RECORD_BYTES: usize = 256 * 1024 * 1024;
const MAX_TURN_FRAGMENT_ITEMS: usize = 50;
const PREFIX_FINGERPRINT_BYTES: u64 = 64 * 1024;
const SCAN_FINGERPRINT_BYTES: u64 = 4 * 1024;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const READER_KEY: &str = "reader";
const READER_VERSION: &str = "2";
const RESUME_POINT_KEY: &str = "resume_point";
const TYPES: [&str; 5] = ["user", "assistant", "system", "progress", "attachment"];

/// `error.provider.messageTooLarge` for Claude (256 MB).
pub const TEXT_LINE_TOO_LONG: &str = "CodeBot stopped Claude because it sent a message larger than 256 MB.";
pub const TEXT_CHANGED: &str = "Claude transcript changed while it was being read.";
pub const TEXT_CYCLE: &str = "Claude transcript contains a parent cycle.";
pub const TEXT_ABORTED: &str = "The history read was stopped.";

/// `ClaudeHistoryOptions`, and the tool name of a bridged call.
#[derive(Clone)]
pub struct ScanOptions {
    pub config_directory: Option<PathBuf>,
    pub project_directory_name: Option<String>,
    pub index_directory: Option<PathBuf>,
    /// `claudeBridgedToolName(name, input)`.
    pub tool_name: fn(&str, &Value) -> String,
}

fn same_name(name: &str, _input: &Value) -> String {
    name.to_owned()
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self { config_directory: None, project_directory_name: None, index_directory: None, tool_name: same_name }
    }
}

/// `ProviderHistoryRequest`.
#[derive(Debug, Clone, Default)]
pub struct HistoryRequest {
    pub thread_id: String,
    pub cwd: Option<String>,
    /// `items: "full"` (else `"none"`).
    pub items_full: bool,
    pub resume_key: Option<String>,
}

/// The consumer of the fragments: `Ok(false)` stops the read.
pub type Consume<'a> = &'a mut dyn FnMut(Value) -> Result<bool, String>;

type Outcome<T> = Result<T, String>;

fn sql(error: rusqlite::Error) -> String {
    error.to_string()
}

fn io(error: std::io::Error) -> String {
    error.to_string()
}

struct Scan<'a> {
    cancelled: &'a dyn Fn() -> bool,
}

impl Scan<'_> {
    fn check(&self) -> Outcome<()> {
        if (self.cancelled)() { Err(TEXT_ABORTED.to_owned()) } else { Ok(()) }
    }
}

/// `scanClaudeHistory(request, consume, options, signal)`.
pub fn scan_claude_history(
    request: &HistoryRequest,
    consume: Consume<'_>,
    options: &ScanOptions,
    cancelled: &dyn Fn() -> bool,
) -> Outcome<()> {
    let scan = Scan { cancelled };
    let Some(transcript) = find_transcript(
        &request.thread_id,
        request.cwd.as_deref(),
        options.config_directory.as_deref(),
        options.project_directory_name.as_deref(),
    ) else {
        return Ok(());
    };
    let index_root = options.index_directory.clone().unwrap_or_else(std::env::temp_dir);
    let index_directory = index_root.join("codebot-claude-history");
    std::fs::create_dir_all(&index_directory).map_err(io)?;
    let index_path = index_directory.join(format!("{}.sqlite", sanitize_project_path(&request.thread_id)));
    let gate = scan_gate(&index_path);
    let _turn = gate.lock().unwrap_or_else(PoisonError::into_inner);
    for _attempt in 0..2 {
        scan.check()?;
        let Some(before) = file_identity(&transcript) else { return Ok(()) };
        let database = Connection::open(&index_path).map_err(sql)?;
        database.execute_batch(SCHEMA).map_err(sql)?;
        let stored = read_history_state(&database)?;
        let reset = match &stored {
            None => true,
            Some(stored) => {
                let committed_prefix = prefix_hash(&transcript, stored.identity.size.min(PREFIX_FINGERPRINT_BYTES as f64) as u64)?;
                let committed_scan = if before.size >= stored.scan_offset {
                    Some(scan_boundary_hash(&transcript, stored.scan_offset as u64)?)
                } else {
                    None
                };
                stored.identity.dev != before.dev
                    || stored.identity.ino != before.ino
                    || before.size < stored.identity.size
                    || before.size < stored.scan_offset
                    || committed_prefix != stored.identity.prefix_hash
                    || committed_scan.as_deref() != Some(stored.scan_hash.as_str())
                    || (before.size == stored.scan_offset && before.mtime_ms != stored.identity.mtime_ms)
            }
        };
        if reset {
            reset_index(&database)?;
        }
        let start = if reset { 0 } else { stored.as_ref().map_or(0, |stored| stored.scan_offset as u64) };
        let next = build_index(&scan, &transcript, &database, start, before.size as u64, &before)?;
        let after = file_identity(&transcript);
        let after_prefix = match &after {
            Some(_) => Some(prefix_hash(&transcript, (before.size as u64).min(PREFIX_FINGERPRINT_BYTES))?),
            None => None,
        };
        let Some(after) = after.filter(|after| !changed(&before, after) && after_prefix.as_deref() == Some(before.prefix_hash.as_str()))
        else {
            reset_index(&database)?;
            continue;
        };
        write_history_state(&database, &after, next, &scan_boundary_hash(&transcript, next)?)?;
        select_conversation(&scan, &database)?;
        populate_turn_metadata(&scan, &database, &transcript, request.items_full, options)?;
        if !request.items_full {
            emit_metadata(&scan, &database, consume)?;
        } else {
            let from = request.resume_key.as_deref().map_or(Ok(0), |key| resume_start_seq(&database, key))?;
            if emit_turns(&scan, &database, &transcript, consume, from, options)?
                && let Some(key) = &request.resume_key
            {
                write_resume_point(&database, key)?;
            }
        }
        return Ok(());
    }
    Err(TEXT_CHANGED.to_owned())
}

/// `oneScanAtATime(indexPath, scan)`: one scan of an index at a time in this process.
fn scan_gate(path: &Path) -> Arc<Mutex<()>> {
    static GATES: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let mut gates = GATES.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner);
    gates.retain(|_, gate| Arc::strong_count(gate) > 1);
    Arc::clone(gates.entry(path.to_path_buf()).or_default())
}

// ---------- the file ----------

#[derive(Debug, Clone, PartialEq)]
struct FileIdentity {
    dev: f64,
    ino: f64,
    size: f64,
    mtime_ms: f64,
    prefix_hash: String,
}

fn file_identity(path: &Path) -> Option<FileIdentity> {
    let metadata = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev() as f64, metadata.ino() as f64)
    };
    #[cfg(not(unix))]
    let (dev, ino) = (0.0, 0.0);
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |since| since.as_secs() as f64 * 1000.0 + f64::from(since.subsec_nanos()) / 1e6);
    let size = metadata.len();
    Some(FileIdentity {
        dev,
        ino,
        size: size as f64,
        mtime_ms,
        prefix_hash: prefix_hash(path, size.min(PREFIX_FINGERPRINT_BYTES)).ok()?,
    })
}

fn changed(before: &FileIdentity, after: &FileIdentity) -> bool {
    before.dev != after.dev || before.ino != after.ino || after.size < before.size || after.mtime_ms < before.mtime_ms
}

fn hash_range(path: &Path, start: u64, length: u64) -> Outcome<String> {
    let mut hash = Sha256::new();
    if length > 0 {
        let mut file = File::open(path).map_err(io)?;
        file.seek(SeekFrom::Start(start)).map_err(io)?;
        let mut buffer = Vec::new();
        file.take(length).read_to_end(&mut buffer).map_err(io)?;
        hash.update(&buffer);
    }
    Ok(hex(&hash.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `prefixHash(file, length)`.
fn prefix_hash(path: &Path, length: u64) -> Outcome<String> {
    hash_range(path, 0, length)
}

/// `scanBoundaryHash(file, offset)`: the 4 KiB before the offset.
fn scan_boundary_hash(path: &Path, offset: u64) -> Outcome<String> {
    let start = offset.saturating_sub(SCAN_FINGERPRINT_BYTES);
    hash_range(path, start, offset - start)
}

/// One line of the transcript: its text (no line end), its bytes (with a `\r`, without the `\n`), whether a `\n`
/// ended it, and where it starts.
struct TranscriptLine {
    line: String,
    byte_length: u64,
    complete: bool,
    offset: u64,
}

/// `readTranscriptLines(file, signal, start, end)`: each line from `start` to `end`, read as a stream.
fn for_each_line(
    scan: &Scan<'_>,
    path: &Path,
    start: u64,
    end: u64,
    mut visit: impl FnMut(TranscriptLine) -> Outcome<()>,
) -> Outcome<()> {
    if start >= end {
        return Ok(());
    }
    let mut file = File::open(path).map_err(io)?;
    file.seek(SeekFrom::Start(start)).map_err(io)?;
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, file.take(end - start));
    let mut offset = start;
    let mut raw = Vec::new();
    loop {
        scan.check()?;
        raw.clear();
        let read = reader.read_until(b'\n', &mut raw).map_err(io)?;
        if read == 0 {
            return Ok(());
        }
        let complete = raw.last() == Some(&b'\n');
        if complete {
            raw.pop();
        }
        if raw.len() > MAX_TRANSCRIPT_RECORD_BYTES {
            return Err(TEXT_LINE_TOO_LONG.to_owned());
        }
        let line = if complete { raw.strip_suffix(b"\r").unwrap_or(&raw) } else { &raw[..] };
        let byte_length = raw.len() as u64;
        visit(TranscriptLine { line: String::from_utf8_lossy(line).into_owned(), byte_length, complete, offset })?;
        offset += byte_length + 1;
    }
}

/// `findTranscript(threadId, cwd, configDirectory, projectDirectoryName)`.
pub fn find_transcript(
    thread_id: &str,
    cwd: Option<&str>,
    configured_directory: Option<&Path>,
    configured_project_name: Option<&str>,
) -> Option<PathBuf> {
    let root = configured_directory.map(Path::to_path_buf).unwrap_or_else(|| {
        std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(crate::sessions::home_dir()).join(".claude"))
    });
    let projects = root.join("projects");
    let project = configured_project_name
        .map(str::to_owned)
        .or_else(|| std::env::var("CLAUDE_CODE_PROJECT_DIR_NAME").ok())
        .or_else(|| cwd.map(|cwd| sanitize_project_path(&resolve(cwd).to_string_lossy())));
    let file_name = format!("{thread_id}.jsonl");
    if let Some(project) = project {
        let exact = projects.join(project).join(&file_name);
        if std::fs::metadata(&exact).is_ok() {
            return Some(exact);
        }
    }
    let entries = std::fs::read_dir(&projects).ok()?;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let candidate = projects.join(entry.file_name()).join(&file_name);
        if std::fs::metadata(&candidate).is_ok() {
            return Some(candidate);
        }
    }
    None
}

/// `path.resolve(cwd)`: absolute, with `.` and `..` folded.
fn resolve(path: &str) -> PathBuf {
    let joined = std::env::current_dir().unwrap_or_default().join(path);
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `sanitizeProjectPath(path)`: every character that is not an ASCII letter or digit becomes `-`.
pub fn sanitize_project_path(path: &str) -> String {
    path.encode_utf16().map(|unit| if unit < 128 && (unit as u8).is_ascii_alphanumeric() { unit as u8 as char } else { '-' }).collect()
}

// ---------- records ----------

/// `parseRecord(line)`: the fields of a transcript line, or none.
fn parse_record(line: &str) -> Option<Map<String, Value>> {
    let value = crate::sessions::json_line(line).ok()?;
    let record = value.as_object()?;
    let kind = record.get("type")?.as_str()?;
    record.get("uuid")?.as_str()?;
    TYPES.contains(&kind).then(|| record.clone())
}

fn string_or_null(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_owned)
}

/// `a ?? b` over two record fields.
fn either<'a>(record: &'a Map<String, Value>, first: &str, second: &str) -> Option<&'a Value> {
    match record.get(first) {
        None | Some(Value::Null) => record.get(second),
        some => some,
    }
}

/// `String.prototype.trim`.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}' | '\u{a}' | '\u{b}' | '\u{c}' | '\u{d}' | '\u{20}' | '\u{a0}' | '\u{1680}' | '\u{2028}' | '\u{2029}'
                | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
        ) || ('\u{2000}'..='\u{200a}').contains(&c)
    })
}

// ---------- the index ----------

struct HistoryState {
    identity: FileIdentity,
    scan_offset: f64,
    scan_hash: String,
}

/// `Number(text)` for the stored numbers.
fn js_number(text: &str) -> f64 {
    let text = js_trim(text);
    if text.is_empty() {
        return 0.0;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

fn read_history_state(database: &Connection) -> Outcome<Option<HistoryState>> {
    let mut statement = database.prepare("SELECT key, value FROM history_meta").map_err(sql)?;
    let rows = statement
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(sql)?;
    let mut values: HashMap<String, String> = HashMap::new();
    for row in rows {
        let (key, value) = row.map_err(|_| "Invalid Claude history index row.".to_owned())?;
        values.insert(key, value);
    }
    let keys = ["dev", "ino", "size", "mtime_ms", "prefix_hash", "scan_offset", "scan_hash"];
    if values.get(READER_KEY).map(String::as_str) != Some(READER_VERSION) || keys.iter().any(|key| !values.contains_key(*key)) {
        return Ok(None);
    }
    let number = |key: &str| js_number(&values[key]);
    let (dev, ino, size, mtime_ms, scan_offset) =
        (number("dev"), number("ino"), number("size"), number("mtime_ms"), number("scan_offset"));
    if ![dev, ino, size, mtime_ms, scan_offset].iter().all(|value| value.is_finite()) {
        return Err("Invalid Claude history index metadata.".to_owned());
    }
    Ok(Some(HistoryState {
        identity: FileIdentity { dev, ino, size, mtime_ms, prefix_hash: values["prefix_hash"].clone() },
        scan_offset,
        scan_hash: values["scan_hash"].clone(),
    }))
}

/// `String(number)` for the stored numbers (integers without a fraction).
fn js_number_text(value: f64) -> String {
    match crate::slash::num(value) {
        Value::Number(number) => number.to_string(),
        other => other.to_string(),
    }
}

fn write_history_state(database: &Connection, identity: &FileIdentity, scan_offset: u64, scan_hash: &str) -> Outcome<()> {
    let mut write = database
        .prepare("INSERT INTO history_meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")
        .map_err(sql)?;
    for (key, value) in [
        ("dev", js_number_text(identity.dev)),
        ("ino", js_number_text(identity.ino)),
        ("size", js_number_text(identity.size)),
        ("mtime_ms", js_number_text(identity.mtime_ms)),
        ("prefix_hash", identity.prefix_hash.clone()),
        ("scan_offset", scan_offset.to_string()),
        ("scan_hash", scan_hash.to_owned()),
        (READER_KEY, READER_VERSION.to_owned()),
    ] {
        write.execute(params![key, value]).map_err(sql)?;
    }
    Ok(())
}

fn reset_index(database: &Connection) -> Outcome<()> {
    database
        .execute_batch(
            "BEGIN; DELETE FROM entries; DELETE FROM selected; DELETE FROM turn_metadata; DELETE FROM history_meta; COMMIT;",
        )
        .map_err(sql)
}

/// Runs `work` in a transaction (`withTransaction`): commit on success, roll back on a failure.
fn transaction<T>(database: &Connection, work: impl FnOnce() -> Outcome<T>) -> Outcome<T> {
    database.execute_batch("BEGIN").map_err(sql)?;
    match work() {
        Ok(value) => {
            database.execute_batch("COMMIT").map_err(sql)?;
            Ok(value)
        }
        Err(error) => {
            let _ = database.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}

/// `buildIndex(file, database, start, size, identity, signal)`: the new lines into `entries`; the next offset.
fn build_index(
    scan: &Scan<'_>,
    path: &Path,
    database: &Connection,
    start: u64,
    size: u64,
    identity: &FileIdentity,
) -> Outcome<u64> {
    transaction(database, || {
        let mut insert = database
            .prepare(
                "INSERT INTO entries
                  (uuid, type, offset, length, parent_uuid, timestamp, session_id, parent_tool_use_id,
                   parent_agent_id, is_sidechain, is_meta, team_name, subtype, compact_metadata, visible_user)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(uuid) DO NOTHING",
            )
            .map_err(sql)?;
        let mut next = start;
        for_each_line(scan, path, start, size, |record| {
            let parsed = if record.complete { parse_record(js_trim(&record.line)) } else { None };
            if let Some(parsed) = parsed {
                let message = parsed.get("message").unwrap_or(&Value::Null);
                let text = message_text(message);
                let kind = parsed["type"].as_str().unwrap_or_default();
                let visible_user = kind == "user"
                    && !text.is_empty()
                    && !is_claude_interrupt_marker(&text)
                    && !is_claude_compaction_summary(&text)
                    && !message_has_tool_result(message);
                let compact = parsed.get("compactMetadata").filter(|value| value.is_object()).map(Value::to_string);
                insert
                    .execute(params![
                        parsed["uuid"].as_str(),
                        kind,
                        record.offset as i64,
                        record.byte_length as i64,
                        string_or_null(parsed.get("parentUuid")),
                        string_or_null(parsed.get("timestamp")),
                        string_or_null(either(&parsed, "sessionId", "session_id")),
                        string_or_null(either(&parsed, "parentToolUseId", "parent_tool_use_id")),
                        string_or_null(either(&parsed, "parentAgentId", "parent_agent_id")),
                        i64::from(parsed.get("isSidechain") == Some(&Value::Bool(true))),
                        i64::from(parsed.get("isMeta") == Some(&Value::Bool(true))),
                        string_or_null(parsed.get("teamName")),
                        string_or_null(parsed.get("subtype")),
                        compact,
                        i64::from(visible_user),
                    ])
                    .map_err(sql)?;
            }
            next = if record.complete { record.offset + record.byte_length + 1 } else { record.offset };
            Ok(())
        })?;
        write_history_state(database, identity, next, &scan_boundary_hash(path, next)?)?;
        Ok(next)
    })
}

/// `selectConversation(database, signal)`: the compaction links, then the chosen branch into `selected`.
fn select_conversation(scan: &Scan<'_>, database: &Connection) -> Outcome<()> {
    transaction(database, || write_selected_conversation(scan, database))
}

fn exists_by_id(database: &Connection, uuid: &str) -> Outcome<bool> {
    database
        .query_row("SELECT 1 FROM entries WHERE uuid = ?", [uuid], |_| Ok(()))
        .optional()
        .map(|row| row.is_some())
        .map_err(sql)
}

fn write_selected_conversation(scan: &Scan<'_>, database: &Connection) -> Outcome<()> {
    let boundaries: Vec<Option<String>> = {
        let mut statement =
            database.prepare("SELECT compact_metadata FROM entries WHERE subtype = 'compact_boundary'").map_err(sql)?;
        let rows = statement.query_map([], |row| row.get::<_, Option<String>>(0)).map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(|_| "Invalid Claude history compaction row.".to_owned())?
    };
    let update_parent = |parent: &str, uuid: &str| -> Outcome<()> {
        database.execute("UPDATE entries SET parent_uuid = ? WHERE uuid = ?", params![parent, uuid]).map(|_| ()).map_err(sql)
    };
    let relink = |parent: &str, anchor: &str, except: &str| -> Outcome<()> {
        database
            .execute("UPDATE entries SET parent_uuid = ? WHERE parent_uuid = ? AND uuid <> ?", params![parent, anchor, except])
            .map(|_| ())
            .map_err(sql)
    };
    for compact in boundaries.into_iter().flatten() {
        if compact.is_empty() {
            continue;
        }
        let Ok(Value::Object(metadata)) = serde_json::from_str::<Value>(&compact) else { continue };
        let preserved = metadata.get("preservedMessages").and_then(Value::as_object);
        if let Some(uuids) = preserved.and_then(|preserved| preserved.get("uuids")).and_then(Value::as_array) {
            let ids: Vec<&str> = uuids.iter().filter_map(Value::as_str).collect();
            let anchor = string_or_null(preserved.and_then(|preserved| preserved.get("anchorUuid")));
            let (Some(anchor), Some(first)) = (anchor.filter(|anchor| !anchor.is_empty()), ids.first().filter(|id| !id.is_empty())) else {
                continue;
            };
            let mut all = true;
            for id in &ids {
                all = all && exists_by_id(database, id)?;
            }
            if !all {
                continue;
            }
            let mut parent = anchor.clone();
            for id in &ids {
                update_parent(&parent, id)?;
                parent = (*id).to_owned();
            }
            relink(&parent, &anchor, first)?;
        } else if let Some(segment) = metadata.get("preservedSegment").and_then(Value::as_object) {
            let field = |key: &str| string_or_null(segment.get(key)).filter(|value| !value.is_empty());
            let (Some(head), Some(anchor), Some(tail)) = (field("headUuid"), field("anchorUuid"), field("tailUuid")) else {
                continue;
            };
            if !exists_by_id(database, &head)? {
                continue;
            }
            update_parent(&anchor, &head)?;
            relink(&tail, &anchor, &head)?;
        }
    }
    database.execute_batch("DELETE FROM selected").map_err(sql)?;
    let leaf: Option<String> = database
        .query_row(
            "SELECT e.uuid FROM entries e
             WHERE NOT EXISTS (SELECT 1 FROM entries child WHERE child.parent_uuid = e.uuid)
             AND e.type IN ('user', 'assistant') AND e.is_sidechain = 0 AND e.is_meta = 0 AND e.team_name IS NULL
             ORDER BY e.seq DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    let fallback = match leaf {
        Some(leaf) => Some(leaf),
        None => database
            .query_row(
                "SELECT e.uuid FROM entries e
                 WHERE NOT EXISTS (SELECT 1 FROM entries child WHERE child.parent_uuid = e.uuid)
                 ORDER BY e.seq DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql)?,
    };
    let Some(fallback) = fallback else { return Ok(()) };
    let mut insert = database.prepare("INSERT OR IGNORE INTO selected (seq) SELECT seq FROM entries WHERE uuid = ?").map_err(sql)?;
    let mut parent_of = database.prepare("SELECT parent_uuid FROM entries WHERE uuid = ?").map_err(sql)?;
    let mut uuid = Some(fallback);
    while let Some(current) = uuid {
        scan.check()?;
        let changes = insert.execute([&current]).map_err(sql)?;
        let parent: Option<Option<String>> = parent_of.query_row([&current], |row| row.get(0)).optional().map_err(sql)?;
        if changes != 1 {
            if parent.is_some() {
                return Err(TEXT_CYCLE.to_owned());
            }
            break;
        }
        uuid = parent.flatten();
    }
    database
        .execute_batch(
            "INSERT OR IGNORE INTO selected (seq)
             SELECT child.seq FROM entries child
             JOIN entries parent ON parent.uuid = child.parent_uuid
             JOIN selected selected_parent ON selected_parent.seq = parent.seq
             WHERE child.type = 'user' AND child.visible_user = 0",
        )
        .map_err(sql)
}

/// One row of `entries` with where its line is.
struct TranscriptRow {
    seq: i64,
    offset: i64,
    length: i64,
    session_id: Option<String>,
}

/// `ClaudeSessionMessage` as read again from the transcript.
struct SessionMessage {
    kind: String,
    uuid: String,
    session_id: String,
    message: Value,
    task_run_id: Option<String>,
}

const ROWS_OF_TURN: &str = "SELECT e.seq, e.uuid, e.type, e.offset, e.length, e.session_id
     FROM entries e JOIN selected s ON s.seq = e.seq
     WHERE e.seq >= ? AND e.seq < ? AND e.is_sidechain = 0 AND e.is_meta = 0 AND e.team_name IS NULL ORDER BY e.seq";

fn rows_of_turn(database: &Connection, start: i64, end: i64) -> Outcome<Vec<TranscriptRow>> {
    let mut statement = database.prepare(ROWS_OF_TURN).map_err(sql)?;
    let rows = statement
        .query_map(params![start, end], |row| {
            Ok(TranscriptRow { seq: row.get(0)?, offset: row.get(3)?, length: row.get(4)?, session_id: row.get(5)? })
        })
        .map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(|_| "Invalid Claude history transcript row.".to_owned())
}

/// `readMessage(file, row)`.
fn read_message(file: &mut File, row: &TranscriptRow) -> Outcome<Option<SessionMessage>> {
    let length = usize::try_from(row.length).map_err(|error| error.to_string())?;
    let mut buffer = vec![0; length];
    file.seek(SeekFrom::Start(row.offset as u64)).map_err(io)?;
    file.read_exact(&mut buffer).map_err(|_| TEXT_CHANGED.to_owned())?;
    let Some(parsed) = parse_record(&String::from_utf8_lossy(&buffer)) else { return Ok(None) };
    let kind = parsed["type"].as_str().unwrap_or_default().to_owned();
    if !matches!(kind.as_str(), "user" | "assistant" | "system") {
        return Ok(None);
    }
    let origin = parsed.get("origin").and_then(Value::as_object);
    let task_run_id = origin
        .filter(|origin| origin.get("kind") == Some(&json!("task-notification")))
        .and_then(|origin| string_or_null(origin.get("runId")));
    Ok(Some(SessionMessage {
        kind,
        uuid: parsed["uuid"].as_str().unwrap_or_default().to_owned(),
        session_id: string_or_null(either(&parsed, "sessionId", "session_id"))
            .or_else(|| row.session_id.clone())
            .unwrap_or_default(),
        message: parsed.get("message").cloned().unwrap_or(Value::Null),
        task_run_id: task_run_id.filter(|id| !id.is_empty()),
    }))
}

/// `messageToolCalls(message)` with the bridged tool names.
fn tool_calls(message: &Value, options: &ScanOptions) -> Vec<(String, String)> {
    let Some(content) = message.as_object().and_then(|message| message.get("content")).and_then(Value::as_array) else {
        return Vec::new();
    };
    content
        .iter()
        .filter_map(Value::as_object)
        .filter(|block| block.get("type") == Some(&json!("tool_use")))
        .filter_map(|block| {
            let id = block.get("id").and_then(Value::as_str).filter(|id| !id.is_empty())?;
            let name = block.get("name").and_then(Value::as_str).filter(|name| !name.is_empty())?;
            Some((id.to_owned(), (options.tool_name)(name, block.get("input").unwrap_or(&Value::Null))))
        })
        .collect()
}

/// `text.slice(beforeThinking.length)` (UTF-16 units).
fn after_prefix(text: &str, prefix: &str) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let skip = prefix.encode_utf16().count().min(units.len());
    String::from_utf16_lossy(&units[skip..])
}

struct TurnMetadata {
    turn_id: String,
    start_seq: i64,
    end_seq: i64,
    timestamp: Option<String>,
    final_answer_uuid: Option<String>,
}

/// `populateTurnMetadata(database, file, includeAnswerMetadata, signal)`.
fn populate_turn_metadata(
    scan: &Scan<'_>,
    database: &Connection,
    path: &Path,
    include_answers: bool,
    options: &ScanOptions,
) -> Outcome<()> {
    transaction(database, || {
        database.execute_batch("DELETE FROM turn_metadata").map_err(sql)?;
        let turns: Vec<(i64, String, Option<String>)> = {
            let mut statement = database
                .prepare(
                    "SELECT e.seq, e.uuid, e.timestamp FROM entries e JOIN selected s ON s.seq = e.seq
                     WHERE e.type = 'user' AND e.visible_user = 1 ORDER BY e.seq",
                )
                .map_err(sql)?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map_err(sql)?;
            rows.collect::<Result<_, _>>().map_err(|_| "Invalid Claude history turn row.".to_owned())?
        };
        let mut file = if include_answers { Some(File::open(path).map_err(io)?) } else { None };
        for (seq, uuid, timestamp) in turns {
            scan.check()?;
            let next: Option<i64> = database
                .query_row(
                    "SELECT MIN(e.seq) AS seq FROM entries e JOIN selected s ON s.seq = e.seq
                     WHERE e.type = 'user' AND e.visible_user = 1 AND e.seq > ?",
                    [seq],
                    |row| row.get(0),
                )
                .map_err(sql)?;
            let end = next.unwrap_or(MAX_SAFE_INTEGER);
            let answer = match file.as_mut() {
                Some(file) => find_final_answer(scan, database, file, seq, end, options)?,
                None => None,
            };
            database
                .execute(
                    "INSERT OR REPLACE INTO turn_metadata (turn_id, start_seq, end_seq, timestamp, final_answer_uuid) VALUES (?, ?, ?, ?, ?)",
                    params![uuid, seq, end, timestamp, answer],
                )
                .map_err(sql)?;
        }
        Ok(())
    })
}

/// `findFinalAnswer(database, file, start, end, signal)`.
fn find_final_answer(
    scan: &Scan<'_>,
    database: &Connection,
    file: &mut File,
    start: i64,
    end: i64,
    options: &ScanOptions,
) -> Outcome<Option<String>> {
    let mut answer = None;
    for row in rows_of_turn(database, start, end)? {
        scan.check()?;
        let Some(message) = read_message(file, &row)? else { continue };
        if message.kind != "assistant" || is_no_response_placeholder(&message.message) {
            continue;
        }
        let text = message_text(&message.message);
        let thinking = message_thinking(&message.message);
        let ends_step = !tool_calls(&message.message, options).is_empty();
        if thinking.is_empty() && text.is_empty() && !ends_step {
            continue;
        }
        let before = if thinking.is_empty() { String::new() } else { text_before_thinking(&message.message) };
        if !thinking.is_empty() {
            answer = None;
        }
        if !after_prefix(&text, &before).is_empty() {
            answer = Some(message.uuid.clone());
        }
        if ends_step {
            answer = None;
        }
    }
    Ok(answer)
}

/// `turnStartedAt(timestamp, sequence)`: seconds, else the sequence.
fn turn_started_at(timestamp: Option<&str>, sequence: i64) -> Value {
    match timestamp.filter(|text| !text.is_empty()).and_then(crate::sessions::parse_iso_ms) {
        Some(ms) => crate::slash::num(ms as f64 / 1000.0),
        None => json!(sequence),
    }
}

const TURN_COLUMNS: &str = "SELECT turn_id, start_seq, end_seq, timestamp, final_answer_uuid FROM turn_metadata";

fn turn_metadata(row: &rusqlite::Row<'_>) -> rusqlite::Result<TurnMetadata> {
    Ok(TurnMetadata {
        turn_id: row.get(0)?,
        start_seq: row.get(1)?,
        end_seq: row.get(2)?,
        timestamp: row.get(3)?,
        final_answer_uuid: row.get(4)?,
    })
}

/// `emitMetadata(database, consume, signal)`: one empty fragment per turn, newest first.
fn emit_metadata(scan: &Scan<'_>, database: &Connection, consume: Consume<'_>) -> Outcome<()> {
    let mut cursor = MAX_SAFE_INTEGER;
    let query = format!("{TURN_COLUMNS} WHERE start_seq < ? ORDER BY start_seq DESC LIMIT 1");
    loop {
        scan.check()?;
        let Some(row) = database.query_row(&query, [cursor], turn_metadata).optional().map_err(sql)? else {
            return Ok(());
        };
        cursor = row.start_seq;
        let fragment = json!({
            "turnId": row.turn_id,
            "status": "completed",
            "startedAt": turn_started_at(row.timestamp.as_deref(), row.start_seq),
            "items": [],
            "complete": true,
        });
        if !consume(fragment)? {
            return Ok(());
        }
    }
}

/// `emitTurns(database, file, consume, signal, fromSeq)`: `false` when the consumer stopped.
fn emit_turns(
    scan: &Scan<'_>,
    database: &Connection,
    path: &Path,
    consume: Consume<'_>,
    from: i64,
    options: &ScanOptions,
) -> Outcome<bool> {
    let mut cursor = MAX_SAFE_INTEGER;
    let query = format!("{TURN_COLUMNS} WHERE start_seq < ? AND start_seq >= ? ORDER BY start_seq DESC LIMIT 1");
    loop {
        scan.check()?;
        let Some(row) = database.query_row(&query, [cursor, from], turn_metadata).optional().map_err(sql)? else {
            return Ok(true);
        };
        cursor = row.start_seq;
        if !emit_turn_fragments(scan, database, path, &row, &mut *consume, options)? {
            return Ok(false);
        }
    }
}

/// The turns of `turn_metadata` in order, their digest and the start of the last one (`turnListDigest`).
fn turn_list_digest(database: &Connection, limit: i64) -> Outcome<Option<(i64, String, i64)>> {
    let rows: Vec<(String, i64, i64, Option<String>)> = {
        let mut statement = database
            .prepare("SELECT turn_id, start_seq, end_seq, final_answer_uuid FROM turn_metadata ORDER BY start_seq LIMIT ?")
            .map_err(sql)?;
        let rows = statement.query_map([limit], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).map_err(sql)?;
        rows.collect::<Result<_, _>>().map_err(|_| "Invalid Claude history turn row.".to_owned())?
    };
    let Some(last) = rows.last() else { return Ok(None) };
    let before: i64 =
        database.query_row("SELECT COUNT(*) AS count FROM selected WHERE seq < ?", [last.1], |row| row.get(0)).map_err(sql)?;
    let mut hash = Sha256::new();
    for (turn, start, end, answer) in &rows[..rows.len() - 1] {
        hash.update(format!("{}\n", json!([turn, start, end, answer])));
    }
    hash.update(json!([last.0, last.1, before]).to_string());
    Ok(Some((rows.len() as i64, hex(&hash.finalize()), last.1)))
}

/// `resumeStartSeq(database, resumeKey)`.
fn resume_start_seq(database: &Connection, key: &str) -> Outcome<i64> {
    let stored: Option<String> = database
        .query_row("SELECT value FROM history_meta WHERE key = ?", [RESUME_POINT_KEY], |row| row.get(0))
        .optional()
        .map_err(sql)?;
    let Some(Ok(Value::Object(stored))) = stored.map(|text| serde_json::from_str::<Value>(&text)) else { return Ok(0) };
    let Some(turns) = stored.get("turns").and_then(Value::as_f64) else { return Ok(0) };
    if stored.get("key") != Some(&json!(key)) {
        return Ok(0);
    }
    // `LIMIT ?` with a JS number: SQLite takes the integer part of a whole number; a fraction fails in node:sqlite
    // too, so such a point (never written) starts again.
    if turns.fract() != 0.0 {
        return Ok(0);
    }
    let current = turn_list_digest(database, turns as i64)?;
    Ok(match current {
        Some((count, digest, last)) if count as f64 == turns && Some(&json!(digest)) == stored.get("digest") => last,
        _ => 0,
    })
}

/// `writeResumePoint(database, resumeKey)`.
fn write_resume_point(database: &Connection, key: &str) -> Outcome<()> {
    match turn_list_digest(database, -1)? {
        None => database.execute("DELETE FROM history_meta WHERE key = ?", [RESUME_POINT_KEY]).map(|_| ()).map_err(sql),
        Some((turns, digest, _)) => database
            .execute(
                "INSERT INTO history_meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![RESUME_POINT_KEY, json!({ "key": key, "turns": turns, "digest": digest }).to_string()],
            )
            .map(|_| ())
            .map_err(sql),
    }
}

/// The items of one turn, sent in fragments of 50 (`emitTurnFragments`).
struct Fragments<'a, 'b> {
    turn: &'a TurnMetadata,
    consume: Consume<'b>,
    items: Vec<Value>,
    item_offset: usize,
    live_turn_id: Option<String>,
}

impl Fragments<'_, '_> {
    fn flush(&mut self, complete: bool) -> Outcome<bool> {
        let count = self.items.len();
        let mut fragment = json!({
            "turnId": self.turn.turn_id,
            "status": "completed",
            "startedAt": turn_started_at(self.turn.timestamp.as_deref(), self.turn.start_seq),
            "itemOffset": self.item_offset,
            "items": std::mem::take(&mut self.items),
            "complete": complete,
        });
        if let Some(live) = &self.live_turn_id {
            fragment["liveTurnId"] = json!(live);
        }
        let result = (self.consume)(fragment)?;
        self.item_offset += count;
        Ok(result)
    }

    /// `addItem(item)`: `false` when the consumer stopped.
    fn add(&mut self, item: Value) -> Outcome<bool> {
        self.items.push(item);
        if self.items.len() < MAX_TURN_FRAGMENT_ITEMS {
            return Ok(true);
        }
        self.flush(false)
    }
}

/// `taskNotificationTurnId(message)`: the last `<task-id>` of the text with the run id.
fn task_notification_turn_id(message: &SessionMessage) -> Option<String> {
    let text = message_text(&message.message);
    let mut task = None;
    let mut rest = text.as_str();
    while let Some(start) = rest.find("<task-id>") {
        let after = &rest[start + "<task-id>".len()..];
        let Some(end) = after.find('<') else { break };
        if after[end..].starts_with("</task-id>") && end > 0 {
            task = Some(after[..end].to_owned());
            rest = &after[end + "</task-id>".len()..];
        } else {
            rest = &after[end..];
        }
    }
    let task = task?;
    let run = message.task_run_id.as_deref()?;
    if message.session_id.is_empty() {
        return None;
    }
    Some(claude_task_turn_id(&message.session_id, &task, run))
}

/// `emitTurnFragments(database, file, turn, consume, signal)`: `false` when the consumer stopped.
fn emit_turn_fragments(
    scan: &Scan<'_>,
    database: &Connection,
    path: &Path,
    turn: &TurnMetadata,
    consume: Consume<'_>,
    options: &ScanOptions,
) -> Outcome<bool> {
    let mut file = File::open(path).map_err(io)?;
    let mut out = Fragments { turn, consume, items: Vec::new(), item_offset: 0, live_turn_id: None };
    for row in rows_of_turn(database, turn.start_seq, turn.end_seq)? {
        scan.check()?;
        let Some(message) = read_message(&mut file, &row)? else { continue };
        let text = message_text(&message.message);
        if message.kind == "user" {
            let results = message_tool_results(&message.message);
            for (id, result) in &results {
                let mut item = json!({ "id": id, "type": "toolCall", "status": "completed" });
                if !result.is_empty() {
                    item["text"] = json!(result);
                }
                if !out.add(item)? {
                    return Ok(false);
                }
            }
            if !results.is_empty() {
                continue;
            }
            if row.seq == turn.start_seq && is_claude_task_notification(&text) {
                out.live_turn_id = task_notification_turn_id(&message);
            }
            if row.seq != turn.start_seq
                || text.is_empty()
                || is_claude_interrupt_marker(&text)
                || is_claude_task_notification(&text)
                || is_claude_local_command(&text)
            {
                continue;
            }
            let item = json!({
                "id": message.uuid,
                "type": "userMessage",
                "clientId": message.uuid,
                "content": [{ "type": "text", "text": text }],
            });
            if !out.add(item)? {
                return Ok(false);
            }
            continue;
        }
        if message.kind != "assistant" || is_no_response_placeholder(&message.message) {
            continue;
        }
        let thinking = message_thinking(&message.message);
        let calls = tool_calls(&message.message, options);
        let ends_step = !calls.is_empty();
        if thinking.is_empty() && text.is_empty() && !ends_step {
            continue;
        }
        let before = if thinking.is_empty() { String::new() } else { text_before_thinking(&message.message) };
        if !thinking.is_empty() {
            if !before.is_empty()
                && !out.add(json!({
                    "id": format!("{}:narration", message.uuid),
                    "type": "agentMessage",
                    "phase": "commentary",
                    "text": before,
                }))?
            {
                return Ok(false);
            }
            let item = json!({
                "id": format!("{}:reasoning", message.uuid),
                "type": "agentMessage",
                "phase": "commentary",
                "text": thinking,
            });
            if !out.add(item)? {
                return Ok(false);
            }
        }
        let answer = after_prefix(&text, &before);
        if !answer.is_empty() {
            let mut item = json!({ "id": message.uuid, "type": "agentMessage", "text": answer });
            if turn.final_answer_uuid.as_deref() != Some(message.uuid.as_str()) || ends_step {
                item["phase"] = json!("commentary");
            }
            if !out.add(item)? {
                return Ok(false);
            }
        }
        for (id, name) in calls {
            if !out.add(json!({ "id": id, "type": "toolCall", "name": name, "status": "in_progress" }))? {
                return Ok(false);
            }
        }
    }
    out.flush(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_paths_are_sanitized_like_ts() {
        assert_eq!(sanitize_project_path("/work/my proj.x"), "-work-my-proj-x");
        assert_eq!(sanitize_project_path("é"), "-");
        assert_eq!(sanitize_project_path("😀"), "--");
    }

    #[test]
    fn task_ids_take_the_last_tag() {
        let message = SessionMessage {
            kind: "user".into(),
            uuid: "u".into(),
            session_id: "s".into(),
            message: json!({ "role": "user", "content": "<task-id>a</task-id> x <task-id>b</task-id>" }),
            task_run_id: Some("r".into()),
        };
        assert_eq!(task_notification_turn_id(&message), Some(claude_task_turn_id("s", "b", "r")));
    }
}
