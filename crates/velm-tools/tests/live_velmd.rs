//! The tools against a real velmd, in a temporary data folder (never the user's).
//!
//! velmd comes from `VELMD_BIN`, else `~/Developer/.cargo-target-velm/debug/velmd` (build it in the Velm repo with
//! `~/Developer/velm-lock.sh cargo build -p velmd`). Without one, each test says so and passes without running, so
//! a machine with no Velm checkout still builds and tests this crate.
//!
//! A second client plays the Velm tab: it opens the board from `/snapshot` and syncs through `/sync` exactly as the
//! browser does, so these tests show that an agent's edit reaches an open tab and that both sides' edits merge.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine;
use codebot_velm_tools::answer::answer_text;
use codebot_velm_tools::tools::{self, run_unchecked};
use codebot_velm_tools::{Endpoint, Locate, set_locator};
use loro::VersionVector;
use serde_json::{Value, json};
use vellum_doc::{Board, ItemKind, NewItem, Placement, StyledText, Version};

/// One velmd at a time: the locator and the board cache are process-wide.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn velmd_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("VELMD_BIN") {
        return Some(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME")?;
    let built = PathBuf::from(home).join("Developer/.cargo-target-velm/debug/velmd");
    built.is_file().then_some(built)
}

struct Velmd {
    child: Child,
    url: String,
    token: String,
    dir: PathBuf,
    _scratch: Option<tempfile::TempDir>,
}

impl Velmd {
    /// A velmd on a new temporary folder, or `None` when there is no velmd to run.
    fn start() -> Option<Self> {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().to_path_buf();
        Self::start_in(dir, Some(scratch))
    }

    fn start_in(dir: PathBuf, scratch: Option<tempfile::TempDir>) -> Option<Self> {
        let Some(binary) = velmd_binary() else {
            eprintln!("SKIPPED: no velmd (set VELMD_BIN, or build it with ~/Developer/velm-lock.sh cargo build -p velmd)");
            return None;
        };
        let token = blake3::hash(format!("{:?}{}", Instant::now(), std::process::id()).as_bytes()).to_hex().to_string();
        let help = Command::new(&binary).arg("--help").output().expect("velmd --help");
        let sidecar = String::from_utf8_lossy(&help.stdout).contains("--sidecar");
        let mut command = Command::new(&binary);
        command.env("VELMD_TOKEN", &token).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let url;
        let child;
        if sidecar {
            command.args(["serve", "--sidecar", "--port", "0", "--data-dir"]).arg(&dir);
            let mut started = command.spawn().expect("velmd starts");
            let stdout = started.stdout.take().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Ok(value) = serde_json::from_str::<Value>(&line)
                        && value["velmd"].is_string()
                    {
                        let _ = tx.send(value);
                    }
                }
            });
            let ready = rx.recv_timeout(Duration::from_secs(60)).expect("velmd printed its ready line");
            assert_eq!(ready["velmd"], "ready", "{ready}");
            url = format!("http://127.0.0.1:{}", ready["port"]);
            child = started;
        } else {
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            for sub in ["boards", "blobs"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            command
                .args(["serve", "--data"])
                .arg(dir.join("boards"))
                .arg("--blobs")
                .arg(dir.join("blobs"))
                .args(["--addr", &format!("127.0.0.1:{port}")]);
            child = command.spawn().expect("velmd starts");
            url = format!("http://127.0.0.1:{port}");
            let deadline = Instant::now() + Duration::from_secs(60);
            while ureq::get(format!("{url}/api/v1/health")).call().is_err() {
                assert!(Instant::now() < deadline, "velmd did not answer /health");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let server = Self { child, url, token, dir, _scratch: scratch };
        server.install();
        Some(server)
    }

    fn install(&self) {
        let endpoint = Endpoint::new(self.url.clone(), Some(self.token.clone()));
        set_locator(Arc::new(TestLocator { endpoint, data: self.dir.clone() }));
        codebot_velm_tools::live::BOARDS.clear();
    }

    /// The crate's own client for this velmd.
    fn client(&self) -> codebot_velm_tools::velmd::Velmd {
        codebot_velm_tools::velmd::Velmd::new(&Endpoint::new(self.url.clone(), Some(self.token.clone())))
    }

    /// Stops velmd and keeps its folder, for a restart on the same data.
    fn stop(mut self) -> (PathBuf, Option<tempfile::TempDir>) {
        self.halt();
        (self.dir.clone(), self._scratch.take())
    }

    fn halt(&mut self) {
        // Closing stdin is the clean stop; kill if it takes too long.
        drop(self.child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn agent(&self) -> ureq::Agent {
        ureq::Agent::new_with_config(ureq::Agent::config_builder().http_status_as_error(false).build())
    }

    fn get(&self, path: &str) -> (u16, Vec<u8>) {
        let mut response = self
            .agent()
            .get(format!("{}{path}", self.url))
            .header("Authorization", format!("Bearer {}", self.token))
            .call()
            .unwrap();
        let status = response.status().as_u16();
        let mut body = Vec::new();
        response.body_mut().as_reader().read_to_end(&mut body).unwrap();
        (status, body)
    }

    fn post(&self, path: &str, content_type: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut response = self
            .agent()
            .post(format!("{}{path}", self.url))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Content-Type", content_type)
            .send(body)
            .unwrap();
        let status = response.status().as_u16();
        let mut out = Vec::new();
        response.body_mut().with_config().limit(1 << 30).read_to_vec().map(|b| out = b).unwrap();
        (status, out)
    }
}

/// The locator a test installs: this velmd, and its data folder (as velm-host's locator gives it). It cannot show a
/// board: there is no app around it.
struct TestLocator {
    endpoint: Endpoint,
    data: PathBuf,
}

impl Locate for TestLocator {
    fn locate(&self) -> Result<Endpoint, String> {
        Ok(self.endpoint.clone())
    }

    fn data_dir(&self) -> Option<PathBuf> {
        Some(self.data.clone())
    }
}

impl Drop for Velmd {
    fn drop(&mut self) {
        self.halt();
    }
}

/// A Velm tab: its own copy of the board, synced through `/sync` as the browser syncs.
struct Tab<'a> {
    server: &'a Velmd,
    id: String,
    board: Board,
}

impl<'a> Tab<'a> {
    fn open(server: &'a Velmd, id: &str) -> Self {
        let (status, bytes) = server.get(&format!("/api/v1/boards/{id}/snapshot"));
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
        Self { server, id: id.to_owned(), board: Board::from_bytes(&bytes).unwrap() }
    }

    /// Sends what this tab has that the server lacks (everything, which the server deduplicates) and takes the rest.
    fn sync(&mut self) {
        let version = self.board.version().encode();
        let delta = self.board.export_since(&Version::empty()).unwrap();
        let mut body = (version.len() as u32).to_le_bytes().to_vec();
        body.extend_from_slice(&version);
        body.extend_from_slice(&delta);
        let (status, reply) = self.server.post(&format!("/api/v1/boards/{}/sync", self.id), "application/octet-stream", &body);
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&reply));
        let (server, updates) = codebot_velm_tools::velmd::split_frame(&reply).unwrap();
        if !updates.is_empty() {
            self.board.apply(&updates).unwrap();
        }
        let server = VersionVector::decode(&server).unwrap();
        assert!(server.includes_vv(&self.board.crdt().oplog_vv()), "the server took everything this tab has");
    }

    fn texts(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .board
            .items()
            .unwrap()
            .into_iter()
            .filter_map(|item| item.kind.text().map(StyledText::to_plain))
            .collect();
        out.sort();
        out
    }
}

/// A tool's answer, which must be a success, as its JSON.
fn ok(tool: &str, args: Value) -> Value {
    let answer = run_unchecked(tool, &args);
    assert_eq!(answer["success"], true, "{tool} {args}\n→ {}", answer_text(&answer));
    serde_json::from_str(answer_text(&answer)).unwrap()
}

/// A tool's answer, which must be a failure, as its error text.
fn refused(tool: &str, args: Value) -> String {
    let answer = run_unchecked(tool, &args);
    assert_eq!(answer["success"], false, "{tool} {args} should fail\n→ {}", answer_text(&answer));
    let text: Value = serde_json::from_str(answer_text(&answer)).unwrap();
    text["error"].as_str().unwrap().to_owned()
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(width, height, image::Rgba([0x37, 0x6F, 0xF5, 0xFF]))
        .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    bytes
}

fn find<'v>(read: &'v Value, key: &str, field: &str, value: &str) -> &'v Value {
    read[key]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item[field] == value)
        .unwrap_or_else(|| panic!("no {key} with {field} = {value} in {read}"))
}

#[test]
fn an_agent_draws_a_board_that_an_open_tab_sees() {
    let _serial = serial();
    let Some(server) = Velmd::start() else { return };

    let made = ok(tools::CREATE_BOARD, json!({ "title": "Agent test board" }));
    let id = made["board"]["id"].as_str().unwrap().to_owned();
    let listed = ok(tools::LIST_BOARDS, json!({ "query": "agent test" }));
    assert_eq!(listed["boards"][0]["id"], id.as_str(), "{listed}");
    assert_eq!(listed["boards"][0]["title"], "Agent test board");

    // A tab opens the empty board before the agent draws.
    let mut tab = Tab::open(&server, &id);
    assert_eq!(tab.board.item_count(), 0);

    let picture = png(300, 150);
    let added = ok(
        tools::ADD_ITEMS,
        json!({
            "board": "Agent test board",
            "items": [
                { "type": "frame", "ref": "plan", "title": "Plan", "x": 0, "y": 0, "width": 1200, "height": 800 },
                { "type": "sticky", "ref": "a", "text": "**Start** here", "color": "green", "frame": "plan" },
                { "type": "shape", "ref": "b", "shape": "diamond", "text": "Decide", "frame": "plan" },
                { "type": "connector", "from": "a", "to": "b", "label": "then" },
                { "type": "text", "text": "# Notes\n- one\n- two" },
                { "type": "table", "rows": [["Part", "Qty"], ["Hose", 2]] },
                { "type": "chart", "chart": "line", "categories": ["Q1", "Q2"], "series": [{ "name": "Sales", "values": [3, 5] }] },
                { "type": "kanban", "title": "Work", "columns": [{ "title": "To do", "cards": ["Write"] }, { "title": "Done" }] },
                { "type": "mindmap", "root": { "text": "Idea", "children": [{ "text": "Branch" }] } },
                { "type": "image", "data": base64::engine::general_purpose::STANDARD.encode(&picture) },
                { "type": "link", "url": "https://github.com/ibrahimbisen/Velm", "title": "Velm" }
            ]
        }),
    );
    let added = added["added"].as_array().unwrap().clone();
    assert_eq!(added.len(), 11);
    let id_of = |index: usize| added[index]["id"].as_str().unwrap().to_owned();
    let (frame, a, b, connector) = (id_of(0), id_of(1), id_of(2), id_of(3));
    assert_eq!(added[1]["frame"], frame.as_str());
    assert_eq!(added[2]["frame"], frame.as_str());
    assert_eq!((added[9]["width"].as_f64(), added[9]["height"].as_f64()), (Some(300.0), Some(150.0)));

    // The tab's next sync brings every item, bound as the agent drew it.
    tab.sync();
    assert_eq!(tab.board.item_count(), 11);
    let tab_connector = tab.board.item(connector.parse().unwrap()).unwrap();
    let ItemKind::Connector { start, end, .. } = tab_connector.kind else { panic!("not a connector") };
    assert_eq!(start.target.map(|t| t.to_string()), Some(a.clone()));
    assert_eq!(end.target.map(|t| t.to_string()), Some(b.clone()));
    // And the picture is in Velm under its own name.
    let image = tab.board.items().unwrap().into_iter().find_map(|i| match i.kind {
        ItemKind::Image { asset_id, .. } => Some(asset_id),
        _ => None,
    });
    let image = image.expect("an image item");
    assert_eq!(image, blake3::hash(&picture).to_hex().to_string());
    let (status, stored) = server.get(&format!("/api/v1/blobs/{image}"));
    assert_eq!((status, stored == picture), (200, true));

    // The tab edits at the same time as the agent: both edits stay.
    tab.board
        .add(NewItem::new(
            ItemKind::Sticky { text: StyledText::plain("from the tab"), background: None },
            Placement::new(5000.0, 0.0, 199.0, 228.0),
        ))
        .unwrap();
    ok(tools::UPDATE_ITEMS, json!({ "board": id, "items": [{ "id": a, "text": "Start *now*" }] }));
    tab.sync();
    let texts = tab.texts();
    assert!(texts.contains(&"from the tab".to_owned()) && texts.contains(&"Start now".to_owned()), "{texts:?}");

    let read = ok(tools::READ_BOARD, json!({ "board": id }));
    assert_eq!(read["items_total"], 12, "{read}");
    assert_eq!(find(&read, "items", "id", &a)["text"], "Start *now*");
    assert_eq!(find(&read, "items", "id", &a)["color"], "green");
    assert_eq!(find(&read, "items", "id", &b)["shape"], "diamond");
    assert!(read["items"].as_array().unwrap().iter().any(|i| i["text"] == "from the tab"));
    let line = find(&read, "connectors", "id", &connector);
    assert_eq!(line["from"], json!({ "item": a, "anchor": "right" }));
    assert_eq!(line["to"]["item"], b.as_str());
    assert_eq!(line["labels"][0]["text"], "then");
    let kanban = read["items"].as_array().unwrap().iter().find(|i| i["type"] == "kanban").unwrap().clone();
    assert_eq!(kanban["kanban"]["columns"][0]["cards"][0]["label"], "Write");
    let table = read["items"].as_array().unwrap().iter().find(|i| i["type"] == "table").unwrap().clone();
    assert_eq!(table["table"]["rows"][1], json!(["Hose", "2"]));

    // Moving the frame takes what is on it; the bound connector follows by itself.
    let before = find(&read, "items", "id", &a).clone();
    let kanban_id = kanban["id"].as_str().unwrap().to_owned();
    let table_id = table["id"].as_str().unwrap().to_owned();
    ok(
        tools::UPDATE_ITEMS,
        json!({ "board": id, "items": [
            { "id": frame, "dx": 100, "dy": 50, "title": "Plan v2" },
            { "id": kanban_id, "kanban": { "add_cards": [{ "column": "Done", "label": "Ship" }] } },
            { "id": table_id, "table": { "set_cells": [{ "row": 1, "column": 1, "text": "3" }] } },
            { "id": connector, "end_arrow": "none", "dash": "dashed" },
        ]}),
    );
    let read = ok(tools::READ_BOARD, json!({ "board": id, "items": [a, frame, kanban_id, table_id, connector] }));
    let after = find(&read, "items", "id", &a);
    assert_eq!(after["x"].as_f64().unwrap(), before["x"].as_f64().unwrap() + 100.0);
    assert_eq!(after["y"].as_f64().unwrap(), before["y"].as_f64().unwrap() + 50.0);
    assert_eq!(find(&read, "items", "id", &frame)["title"], "Plan v2");
    assert_eq!(find(&read, "items", "id", &kanban_id)["kanban"]["columns"][1]["cards"][0]["label"], "Ship");
    assert_eq!(find(&read, "items", "id", &table_id)["table"]["rows"][1][1], "3");
    assert_eq!(find(&read, "connectors", "id", &connector)["dash"], "dashed");

    // A new picture for the image keeps its width and takes the new shape; a link card takes a new address. Neither
    // `url` is mistaken for the other, and the new picture is in Velm before the tab hears of it.
    let image_id = added[9]["id"].as_str().unwrap().to_owned();
    let link_id = added[10]["id"].as_str().unwrap().to_owned();
    let square = png(64, 64);
    let swapped = ok(
        tools::UPDATE_ITEMS,
        json!({ "board": id, "items": [
            { "id": image_id, "data": format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(&square)) },
            { "id": link_id, "url": "https://example.com/docs" },
        ]}),
    );
    let line = find(&swapped, "updated", "id", &image_id);
    assert_eq!((line["width"].as_f64(), line["height"].as_f64()), (Some(300.0), Some(300.0)), "{swapped}");
    let read = ok(tools::READ_BOARD, json!({ "board": id, "items": [image_id, link_id] }));
    let square_id = blake3::hash(&square).to_hex().to_string();
    assert_eq!(find(&read, "items", "id", &image_id)["asset_id"], square_id.as_str());
    assert_eq!(find(&read, "items", "id", &link_id)["url"], "https://example.com/docs");
    assert_eq!(server.get(&format!("/api/v1/blobs/{square_id}")).0, 200);
    let error = refused(tools::UPDATE_ITEMS, json!({ "board": id, "items": [{ "id": link_id, "data": "aGk=" }] }));
    assert!(error.contains("data"), "{error}");

    // Locked items are refused until unlocked; a delete takes the connectors to what it deletes.
    ok(tools::UPDATE_ITEMS, json!({ "board": id, "items": [{ "id": b, "locked": true }] }));
    let error = refused(tools::UPDATE_ITEMS, json!({ "board": id, "items": [{ "id": b, "x": 0, "y": 0 }] }));
    assert!(error.contains("is locked"), "{error}");
    let error = refused(tools::DELETE_ITEMS, json!({ "board": id, "items": [b] }));
    assert!(error.contains("Nothing was deleted") && error.contains("locked"), "{error}");
    ok(tools::UPDATE_ITEMS, json!({ "board": id, "items": [{ "id": b, "locked": false }] }));
    let deleted = ok(tools::DELETE_ITEMS, json!({ "board": id, "items": [b] }));
    assert_eq!(deleted["deleted"], 2, "{deleted}");
    assert_eq!(deleted["connectors"], json!([connector]));

    // Arranging on the frame files what is arranged there.
    let stickies = ok(tools::ADD_ITEMS, json!({ "board": id, "items": [{ "type": "sticky", "text": "x" }, { "type": "sticky", "text": "y" }] }));
    let ids: Vec<String> = stickies["added"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_owned()).collect();
    let arranged = ok(tools::ARRANGE_ITEMS, json!({ "board": id, "items": ids, "frame": frame, "layout": { "type": "row", "gap": 20 } }));
    assert!(arranged["arranged"].as_array().unwrap().iter().all(|i| i["frame"] == frame.as_str()), "{arranged}");

    tab.sync();
    assert_eq!(tab.board.item_count(), 12, "the tab follows every change");

    // The agent can look at what it drew.
    let answer = run_unchecked(tools::EXPORT_BOARD, &json!({ "board": id }));
    assert_eq!(answer["success"], true, "{}", answer_text(&answer));
    assert_eq!(answer["contentItems"][1]["type"], "inputImage");

    // Everything was saved: a new velmd on the same folder serves the same board.
    let count = tab.board.item_count();
    drop(tab);
    let (dir, scratch) = server.stop();
    let server = Velmd::start_in(dir, scratch).unwrap();
    let read = ok(tools::READ_BOARD, json!({ "board": id }));
    assert_eq!(read["items_total"], count, "{read}");
    drop(server);
}

#[test]
fn mistakes_and_a_missing_velm_answer_plainly() {
    let _serial = serial();
    let Some(server) = Velmd::start() else { return };
    let error = refused(tools::READ_BOARD, json!({ "board": "no such board here" }));
    assert!(error.contains("There is no board with the id or title"), "{error}");

    let made = ok(tools::CREATE_BOARD, json!({ "title": "Mistakes" }));
    let id = made["board"]["id"].as_str().unwrap().to_owned();
    let error = refused(tools::ADD_ITEMS, json!({ "board": id, "items": [{ "type": "connector", "from": "a", "to": "b" }] }));
    assert!(error.contains("items[0].from: \"a\" is neither an item id nor the ref"), "{error}");
    let error = refused(tools::UPDATE_ITEMS, json!({ "board": id, "items": [{ "id": "1@1", "x": 1, "y": 2 }] }));
    assert!(error.contains("there is no item 1@1"), "{error}");
    // A refused call changes nothing.
    assert_eq!(ok(tools::READ_BOARD, json!({ "board": id }))["items_total"], 0);

    // A wrong key, then no velmd at all.
    let wrong = Endpoint::new(server.url.clone(), Some("x".repeat(64)));
    set_locator(Arc::new(move || Ok(wrong.clone())));
    codebot_velm_tools::live::BOARDS.clear();
    let error = refused(tools::LIST_BOARDS, json!({}));
    assert!(error.contains("refused the connection key"), "{error}");
    drop(server);
    let error = refused(tools::LIST_BOARDS, json!({}));
    assert!(error.contains("Velm is not running"), "{error}");
}

#[test]
fn a_miro_paste_becomes_a_board() {
    let _serial = serial();
    let Some(_server) = Velmd::start() else { return };
    let objects = json!([{
        "id": 1,
        "type": 14,
        "widgetData": { "type": "sticker", "json": {
            "_position": { "offsetPx": { "x": 10.0, "y": 20.0 }, "schema": "canvasOffsetPx" },
            "size": { "width": 199, "height": 228 },
            "text": "<p>From Miro</p>"
        }}
    }]);
    let payload = json!({ "boardId": "bTBja0JvYXJkSWQ=", "version": 2, "data": { "objects": objects } }).to_string();
    let shifted: Vec<u8> = payload.bytes().map(|b| b.wrapping_sub(197)).collect();
    let html = format!(
        "<span data-meta=\"&lt;--(miro-data-v1){}(/miro-data-v1)--&gt;\"></span>",
        base64::engine::general_purpose::STANDARD.encode(&shifted)
    );
    let made = ok(tools::IMPORT_MIRO, json!({ "html": html, "title": "From Miro" }));
    assert_eq!(made["board"]["title"], "From Miro");
    assert_eq!(made["items"], 1);
    let read = ok(tools::READ_BOARD, json!({ "board": made["board"]["id"] }));
    assert_eq!(read["items"][0]["text"], "From Miro", "{read}");
    let error = refused(tools::IMPORT_MIRO, json!({ "html": "<p>hello</p>" }));
    assert!(error.contains("could not read that Miro paste"), "{error}");
}

#[test]
fn a_call_that_stops_half_way_never_sends_its_half_change() {
    let _serial = serial();
    let Some(server) = Velmd::start() else { return };
    let made = ok(tools::CREATE_BOARD, json!({ "title": "Half way" }));
    let id = made["board"]["id"].as_str().unwrap().to_owned();
    ok(tools::ADD_ITEMS, json!({ "board": id, "items": [{ "type": "sticky", "text": "kept" }] }));
    let client = server.client();
    let sticky = |text: &str| {
        NewItem::new(ItemKind::Sticky { text: StyledText::plain(text), background: None }, Placement::new(0.0, 0.0, 199.0, 228.0))
    };

    // A failure: the copy is dropped and nothing is sent.
    let failed = codebot_velm_tools::live::BOARDS.with_board(&client, &id, |board| {
        board.add(sticky("failed half")).unwrap();
        Err::<(), _>(codebot_velm_tools::answer::Failure::new("stopped"))
    });
    assert!(failed.is_err());
    // A panic while the board is held poisons its lock: the copy is dropped too, never pushed by a later call.
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = codebot_velm_tools::live::BOARDS.with_board(&client, &id, |board| -> codebot_velm_tools::answer::Outcome<()> {
            board.add(sticky("panicked half")).unwrap();
            panic!("a bug half way through a call");
        });
    }));
    assert!(panicked.is_err());

    ok(tools::ADD_ITEMS, json!({ "board": id, "items": [{ "type": "sticky", "text": "next call" }] }));
    let tab = Tab::open(&server, &id);
    assert_eq!(tab.texts(), vec!["kept".to_owned(), "next call".to_owned()]);
}

#[test]
fn words_titles_and_ids_keep_every_character() {
    let _serial = serial();
    let Some(server) = Velmd::start() else { return };
    let title = "Plan ✨ 计划 — Ünïcödé";
    let made = ok(tools::CREATE_BOARD, json!({ "title": title }));
    let id = made["board"]["id"].as_str().unwrap().to_owned();
    assert_eq!(made["board"]["title"], title);
    // The board is found by its title as well as by its id, also with other letter cases.
    assert_eq!(ok(tools::LIST_BOARDS, json!({ "query": "计划" }))["boards"][0]["id"], id.as_str());
    let words = [
        "👩‍👩‍👧‍👦 family, 🇹🇷 flag, 1️⃣ keycap",
        "مرحبا بالعالم",
        "שלום עולם",
        "e\u{301} combined, Å precomposed",
        "日本語のテキスト、한국어 텍스트",
        "tab\there and a \"quote\"",
    ];
    let items: Vec<Value> = words.iter().map(|text| json!({ "type": "sticky", "text": text })).collect();
    ok(tools::ADD_ITEMS, json!({ "board": "plan ✨ 计划 — ünïcödé", "items": items }));
    let read = ok(tools::READ_BOARD, json!({ "board": title }));
    let mut found: Vec<String> = read["items"].as_array().unwrap().iter().map(|i| i["text"].as_str().unwrap().to_owned()).collect();
    found.sort();
    let mut wanted: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    wanted.sort();
    assert_eq!(found, wanted);
    // An open tab reads the same characters.
    let mut tab_words = Tab::open(&server, &id).texts();
    tab_words.sort();
    assert_eq!(tab_words, wanted);
    let hits = ok(tools::READ_BOARD, json!({ "board": id, "query": "КОМБИНИРОВАННЫЙ" }));
    assert_eq!(hits["matched"], 0);
    let hits = ok(tools::READ_BOARD, json!({ "board": id, "query": "日本語" }));
    assert_eq!(hits["matched"], 1, "{hits}");
}

#[test]
fn a_large_board_is_written_and_read_in_pages() {
    let _serial = serial();
    let Some(server) = Velmd::start() else { return };
    let made = ok(tools::CREATE_BOARD, json!({ "title": "Large" }));
    let id = made["board"]["id"].as_str().unwrap().to_owned();
    let long = "word ".repeat(400);
    for batch in 0..5 {
        let items: Vec<Value> =
            (0..200).map(|n| json!({ "type": "sticky", "text": format!("{batch}-{n} {long}") })).collect();
        let added = ok(tools::ADD_ITEMS, json!({ "board": id, "items": items }));
        assert_eq!(added["added"].as_array().unwrap().len(), 200);
    }
    // Pages until there is no next_offset; every item comes once.
    let mut seen = std::collections::BTreeSet::new();
    let mut offset = 0;
    let mut pages = 0;
    loop {
        let page = ok(tools::READ_BOARD, json!({ "board": id, "offset": offset, "limit": 2000 }));
        assert_eq!(page["items_total"], 1000);
        for item in page["items"].as_array().unwrap() {
            assert!(seen.insert(item["id"].as_str().unwrap().to_owned()), "an item came twice");
        }
        pages += 1;
        match page["next_offset"].as_u64() {
            Some(next) => offset = next,
            None => break,
        }
    }
    assert_eq!(seen.len(), 1000);
    assert!(pages > 1, "a large board comes in pages");
    // The tab sees all of it, and an edit by the tab merges with a later agent edit.
    let mut tab = Tab::open(&server, &id);
    assert_eq!(tab.board.item_count(), 1000);
    tab.board
        .add(NewItem::new(
            ItemKind::Sticky { text: StyledText::plain("tab"), background: None },
            Placement::new(0.0, -5000.0, 199.0, 228.0),
        ))
        .unwrap();
    tab.sync();
    ok(tools::ADD_ITEMS, json!({ "board": id, "items": [{ "type": "text", "text": "agent" }] }));
    tab.sync();
    assert_eq!(tab.board.item_count(), 1002);
}

#[test]
fn files_go_only_where_the_user_keeps_files_and_a_board_is_shown_only_by_the_app() {
    let _serial = serial();
    let Some(server) = Velmd::start() else { return };
    let made = ok(tools::CREATE_BOARD, json!({ "title": "Places" }));
    let id = made["board"]["id"].as_str().unwrap().to_owned();
    // velmd's own folder holds boards and pictures: an export never goes there, also not through a link.
    let error = refused(
        tools::EXPORT_BOARD,
        json!({ "board": id, "format": "svg", "save_to": server.dir.join("boards").join("export.svg").display().to_string() }),
    );
    assert!(error.contains("where CodeBot writes no files"), "{error}");
    let error = refused(tools::EXPORT_BOARD, json!({ "board": id, "format": "pdf" }));
    assert!(error.contains("needs save_to"), "{error}");
    // Outside the app, a board cannot be put on screen: the tool says so plainly.
    let error = refused(tools::OPEN_BOARD, json!({ "board": id }));
    assert!(error.contains("cannot show a board"), "{error}");
    let error = refused(tools::OPEN_BOARD, json!({ "board": "no such board" }));
    assert!(error.contains("There is no board with the id or title"), "{error}");
}

#[test]
fn miro_paste_mistakes_are_refused_before_velm_is_asked() {
    let _serial = serial();
    let Some(_server) = Velmd::start() else { return };
    let dir = tempfile::tempdir().unwrap();
    let error = refused(tools::IMPORT_MIRO, json!({}));
    assert!(error.contains("Give html"), "{error}");
    let error = refused(tools::IMPORT_MIRO, json!({ "html": "<p>x</p>", "path": "/tmp/x.html" }));
    assert!(error.contains("not both"), "{error}");
    let error = refused(tools::IMPORT_MIRO, json!({ "path": "relative.html" }));
    assert!(error.contains("absolute path"), "{error}");
    let missing = dir.path().join("missing.html");
    let error = refused(tools::IMPORT_MIRO, json!({ "path": missing.display().to_string() }));
    assert!(error.contains("cannot be read"), "{error}");
    let binary = dir.path().join("binary.html");
    std::fs::write(&binary, [0xff, 0xfe, 0x00, 0x80]).unwrap();
    let error = refused(tools::IMPORT_MIRO, json!({ "path": binary.display().to_string() }));
    assert!(error.contains("cannot be read as text"), "{error}");
    // Over 8 MiB in bytes (fewer characters than that): refused here, not by velmd.
    let big = "é".repeat(4 * 1024 * 1024 + 1);
    let error = refused(tools::IMPORT_MIRO, json!({ "html": big }));
    assert!(error.contains("larger than 8 MB"), "{error}");
    let error = refused(tools::IMPORT_MIRO, json!({ "html": "<p>x</p>", "title": "t".repeat(121) }));
    assert!(error.contains("at most 120 characters"), "{error}");
}

/// The picture an export answer shows the model, decoded.
fn shown_png(answer: &Value) -> image::DynamicImage {
    let url = answer["contentItems"][1]["imageUrl"].as_str().expect("an image in the answer");
    let data = url.strip_prefix("data:image/png;base64,").expect("a PNG data URL");
    image::load_from_memory(&base64::engine::general_purpose::STANDARD.decode(data).unwrap()).unwrap()
}

#[test]
fn a_board_exports_as_png_svg_and_pdf() {
    let _serial = serial();
    let Some(_server) = Velmd::start() else { return };
    let dir = tempfile::tempdir().unwrap();
    let made = ok(tools::CREATE_BOARD, json!({ "title": "Export ✨" }));
    let id = made["board"]["id"].as_str().unwrap().to_owned();

    // Nothing on the board: said plainly, for each format.
    let error = refused(tools::EXPORT_BOARD, json!({ "board": id }));
    assert!(error.contains("nothing to export on this board"), "{error}");

    let picture = png(120, 80);
    let added = ok(
        tools::ADD_ITEMS,
        json!({ "board": id, "items": [
            { "type": "sticky", "ref": "s", "text": "Loose 🌍 Çalışma", "x": -800, "y": 0 },
            { "type": "frame", "ref": "f", "title": "Page", "x": 0, "y": 0, "width": 600, "height": 400 },
            { "type": "sticky", "text": "In the frame", "frame": "f", "x": 40, "y": 40 },
            { "type": "image", "data": base64::engine::general_purpose::STANDARD.encode(&picture), "frame": "f", "x": 300, "y": 40 },
        ]}),
    );
    let frame = added["added"][1]["id"].as_str().unwrap().to_owned();
    let sticky = added["added"][0]["id"].as_str().unwrap().to_owned();

    // PNG: shown to the model, with the file's own size; scale changes the pixels, not the board.
    let whole = run_unchecked(tools::EXPORT_BOARD, &json!({ "board": id }));
    assert_eq!(whole["success"], true, "{}", answer_text(&whole));
    let info: Value = serde_json::from_str(answer_text(&whole)).unwrap();
    assert_eq!((info["format"].as_str(), info["board"]["id"].as_str()), (Some("png"), Some(id.as_str())));
    let (width, height) = (info["width"].as_u64().unwrap(), info["height"].as_u64().unwrap());
    assert!(width > height, "the loose sticky and the frame side by side: {width}x{height}");
    let half = run_unchecked(tools::EXPORT_BOARD, &json!({ "board": id, "scale": 1 }));
    let shown = shown_png(&half);
    let half: Value = serde_json::from_str(answer_text(&half)).unwrap();
    let half_width = half["width"].as_u64().unwrap();
    assert!(half_width.abs_diff(width / 2) <= 2, "scale 1 is half of the default 2: {half_width} vs {width}");
    assert!(half_width <= 2000, "{half}");
    assert_eq!((u64::from(shown.width()), u64::from(shown.height())), (half_width, half["height"].as_u64().unwrap()));

    // A large PNG is saved whole and shown at most 2000 pixels on its long edge.
    let big = dir.path().join("big.png");
    let large = run_unchecked(tools::EXPORT_BOARD, &json!({ "board": id, "scale": 4, "save_to": big.display().to_string() }));
    let info: Value = serde_json::from_str(answer_text(&large)).unwrap();
    assert!(info["width"].as_u64().unwrap() > 2000, "{info}");
    let real = std::fs::canonicalize(dir.path()).unwrap().join("big.png");
    assert_eq!(info["saved_to"], real.display().to_string(), "the file's real path");
    let saved = image::open(&big).unwrap();
    assert_eq!(u64::from(saved.width()), info["width"].as_u64().unwrap());
    let shown = shown_png(&large);
    assert_eq!(shown.width().max(shown.height()), 2000);

    // One frame: only what is in it.
    let framed = run_unchecked(tools::EXPORT_BOARD, &json!({ "board": id, "frame": frame }));
    let framed: Value = serde_json::from_str(answer_text(&framed)).unwrap();
    assert_eq!(framed["frame"], frame.as_str());
    assert!(framed["width"].as_u64().unwrap() < width, "{framed}");
    let error = refused(tools::EXPORT_BOARD, json!({ "board": id, "frame": sticky }));
    assert!(error.contains("there is no frame"), "{error}");
    let error = refused(tools::EXPORT_BOARD, json!({ "board": id, "frame": "999@999" }));
    assert!(error.contains("there is no frame 999@999"), "{error}");

    // SVG: in the answer, words and picture inside; or written to a new file, never over one.
    let svg = ok(tools::EXPORT_BOARD, json!({ "board": id, "format": "svg" }));
    let text = svg["svg"].as_str().unwrap();
    assert!(text.starts_with("<?xml") || text.starts_with("<svg"), "{}", &text[..80.min(text.len())]);
    // One `<text>` per line, as Velm draws the words: the sticky's words wrap.
    for words in [">In the<", ">frame<", ">Çalışma<", "🌍", ">Page<", "href=\"data:image/png;base64,"] {
        assert!(text.contains(words), "{words} in the SVG:\n{text}");
    }
    let file = dir.path().join("board.svg");
    let saved = ok(tools::EXPORT_BOARD, json!({ "board": id, "format": "svg", "save_to": file.display().to_string() }));
    assert!(saved.get("svg").is_none(), "{saved}");
    assert_eq!(std::fs::read(&file).unwrap().len() as u64, saved["bytes"].as_u64().unwrap());
    let error = refused(tools::EXPORT_BOARD, json!({ "board": id, "format": "svg", "save_to": file.display().to_string() }));
    assert!(error.contains("already exists"), "{error}");

    // PDF: one page per frame, so a board needs one; written to a file.
    let pdf = dir.path().join("board.pdf");
    let saved = ok(tools::EXPORT_BOARD, json!({ "board": id, "format": "pdf", "save_to": pdf.display().to_string() }));
    assert_eq!(saved["format"], "pdf");
    assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF-"));
    let error = refused(tools::EXPORT_BOARD, json!({ "board": id, "format": "pdf", "scale": 2, "save_to": "/tmp/x.pdf" }));
    assert!(error.contains("scale applies only to png"), "{error}");
    ok(tools::DELETE_ITEMS, json!({ "board": id, "items": [frame] }));
    let error = refused(
        tools::EXPORT_BOARD,
        json!({ "board": id, "format": "pdf", "save_to": dir.path().join("none.pdf").display().to_string() }),
    );
    assert!(error.contains("no frames"), "{error}");
    assert!(!dir.path().join("none.pdf").exists(), "a refused export leaves no file");
}
