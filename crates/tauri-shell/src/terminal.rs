use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};
use tauri::{AppHandle, Window, WindowEvent};

const DATA: &str = "terminal:data";
const EXIT: &str = "terminal:exit";

pub const CHANNELS: &[&str] = &[
    "terminal:open",
    "terminal:write",
    "terminal:resize",
    "terminal:kill",
    "terminal:reset",
];

const READ_CHUNK: usize = 64 * 1024;
const MAX_WRITE: usize = 1024 * 1024;
const MIN_SIZE: u16 = 2;
const MAX_SIZE: u16 = 1000;

struct Session {
    window: String,
    master: Box<dyn MasterPty + Send>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Session>>> = LazyLock::new(Mutex::default);

fn sessions() -> MutexGuard<'static, HashMap<String, Session>> {
    SESSIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn handles(channel: &str) -> bool {
    CHANNELS.contains(&channel)
}

pub async fn call(
    app: &AppHandle,
    label: &str,
    channel: &str,
    args: &[Value],
) -> Result<Value, String> {
    let first = args.first().cloned().unwrap_or(Value::Null);
    match channel {
        "terminal:open" => open(app, label, &first),
        "terminal:write" => write(label, &first).map(|()| Value::Null),
        "terminal:resize" => resize(label, &first).map(|()| Value::Null),
        "terminal:kill" => kill(label, &first).map(|()| Value::Null),
        "terminal:reset" => {
            close_window(label);
            Ok(Value::Null)
        }
        _ => Err(format!("{}{channel}", crate::ipc_log::NOT_IMPLEMENTED)),
    }
}

pub fn on_window_event(window: &Window, event: &WindowEvent) {
    if matches!(event, WindowEvent::Destroyed) {
        close_window(window.label());
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("terminal: {key} is missing"))
}

fn dimension(value: &Value, key: &str) -> Result<u16, String> {
    let number = value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("terminal: {key} is missing"))?;
    Ok(u16::try_from(number)
        .unwrap_or(MAX_SIZE)
        .clamp(MIN_SIZE, MAX_SIZE))
}

fn size_of(value: &Value) -> Result<PtySize, String> {
    Ok(PtySize {
        cols: dimension(value, "cols")?,
        rows: dimension(value, "rows")?,
        pixel_width: 0,
        pixel_height: 0,
    })
}

fn working_folder(requested: Option<&str>) -> PathBuf {
    requested
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir())
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn shell_name(command: &CommandBuilder) -> String {
    let program = command
        .get_argv()
        .first()
        .map(|arg| arg.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = Path::new(program.trim_start_matches('-'))
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    name.unwrap_or(program)
}

fn open(app: &AppHandle, label: &str, input: &Value) -> Result<Value, String> {
    let size = size_of(input)?;
    let cwd = working_folder(input.get("cwd").and_then(Value::as_str));
    let pair = native_pty_system()
        .openpty(size)
        .map_err(|error| format!("terminal: {error}"))?;
    let mut command = CommandBuilder::new_default_prog();
    command.cwd(&cwd);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", "CodeBot");
    for name in codebot_bridge::process::OWN_VARIABLES {
        command.env_remove(name);
    }
    let shell = shell_name(&command);
    let mut child = pair
        .slave
        .spawn_command(command)
        .map_err(|error| format!("terminal: {error}"))?;
    drop(pair.slave);
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|error| format!("terminal: {error}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|error| format!("terminal: {error}"))?;
    let killer = child.clone_killer();
    let id = format!("term-{}", uuid::Uuid::new_v4());
    sessions().insert(
        id.clone(),
        Session {
            window: label.to_owned(),
            master: pair.master,
            writer: Arc::new(Mutex::new(writer)),
            killer,
        },
    );
    let (events, window, session) = (app.clone(), label.to_owned(), id.clone());
    let spawned = std::thread::Builder::new()
        .name("terminal-read".into())
        .spawn(move || {
            pump(&events, &window, &session, reader);
            let code = child.wait().map(|status| status.exit_code()).ok();
            sessions().remove(&session);
            let _ = crate::shell::emit_to_window(
                &events,
                &window,
                EXIT,
                json!({ "id": session, "code": code }),
            );
        });
    if let Err(error) = spawned {
        if let Some(mut session) = sessions().remove(&id) {
            let _ = session.killer.kill();
        }
        return Err(format!("terminal: {error}"));
    }
    Ok(json!({ "id": id, "shell": shell, "cwd": cwd.to_string_lossy() }))
}

fn pump(app: &AppHandle, window: &str, id: &str, mut reader: Box<dyn Read + Send>) {
    let mut buffer = vec![0_u8; READ_CHUNK];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        pending.extend_from_slice(&buffer[..read]);
        let complete = complete_utf8_len(&pending);
        if complete == 0 {
            continue;
        }
        let data = String::from_utf8_lossy(&pending[..complete]).into_owned();
        pending.drain(..complete);
        if crate::shell::emit_to_window(app, window, DATA, json!({ "id": id, "data": data }))
            .is_err()
        {
            break;
        }
    }
    if !pending.is_empty() {
        let data = String::from_utf8_lossy(&pending).into_owned();
        let _ = crate::shell::emit_to_window(app, window, DATA, json!({ "id": id, "data": data }));
    }
}

fn complete_utf8_len(bytes: &[u8]) -> usize {
    let len = bytes.len();
    for back in 1..=len.min(3) {
        let byte = bytes[len - back];
        if byte & 0b1100_0000 == 0b1000_0000 {
            continue;
        }
        let needed = match byte {
            b if b & 0b1110_0000 == 0b1100_0000 => 2,
            b if b & 0b1111_0000 == 0b1110_0000 => 3,
            b if b & 0b1111_1000 == 0b1111_0000 => 4,
            _ => 1,
        };
        return if needed > back { len - back } else { len };
    }
    len
}

fn with_session<T>(
    label: &str,
    input: &Value,
    act: impl FnOnce(&mut Session) -> Result<T, String>,
) -> Result<T, String> {
    let id = text(input, "id")?;
    let mut all = sessions();
    match all.get_mut(id) {
        Some(session) if session.window == label => act(session),
        _ => Err("terminal: the session is closed".to_owned()),
    }
}

fn write(label: &str, input: &Value) -> Result<(), String> {
    let data = text(input, "data")?;
    if data.len() > MAX_WRITE {
        return Err("terminal: the input is too long".to_owned());
    }
    let writer = with_session(label, input, |session| Ok(Arc::clone(&session.writer)))?;
    let mut writer = writer.lock().unwrap_or_else(PoisonError::into_inner);
    writer
        .write_all(data.as_bytes())
        .and_then(|()| writer.flush())
        .map_err(|error| format!("terminal: {error}"))
}

fn resize(label: &str, input: &Value) -> Result<(), String> {
    let size = size_of(input)?;
    with_session(label, input, |session| {
        session
            .master
            .resize(size)
            .map_err(|error| format!("terminal: {error}"))
    })
}

fn kill(label: &str, input: &Value) -> Result<(), String> {
    let id = text(input, "id")?;
    let removed = {
        let mut all = sessions();
        match all.get(id) {
            Some(session) if session.window == label => all.remove(id),
            _ => None,
        }
    };
    if let Some(mut session) = removed {
        let _ = session.killer.kill();
    }
    Ok(())
}

fn close_window(label: &str) {
    let closed: Vec<Session> = {
        let mut all = sessions();
        let ids: Vec<String> = all
            .iter()
            .filter(|(_, session)| session.window == label)
            .map(|(id, _)| id.clone())
            .collect();
        ids.iter().filter_map(|id| all.remove(id)).collect()
    };
    for mut session in closed {
        let _ = session.killer.kill();
    }
}
