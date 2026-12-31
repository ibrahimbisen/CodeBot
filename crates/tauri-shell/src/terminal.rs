use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Value, json};
use tauri::{AppHandle, Window, WindowEvent};

const DATA: &str = "terminal:data";
const EXIT: &str = "terminal:exit";

pub const CHANNELS: &[&str] = &[
    "terminal:open",
    "terminal:write",
    "terminal:shown",
    "terminal:resize",
    "terminal:kill",
    "terminal:reset",
];

const READ_CHUNK: usize = 64 * 1024;
const MAX_WRITE: usize = 1024 * 1024;
const MAX_WAITING_INPUT: usize = 8 * MAX_WRITE;
/// The output that may wait for the page, in UTF-16 units as the page counts. The page tells what it has shown in steps
/// of 64 K (`SHOWN_STEP` of `terminal-sessions.ts`), so `RESUME_OUTPUT` must be more than one step.
const PAUSE_OUTPUT: usize = 512 * 1024;
const RESUME_OUTPUT: usize = 128 * 1024;
const MAX_WAITING_OUTPUT: usize = 32 * 1024 * 1024;
const PAGE_SLEEPS: Duration = Duration::from_secs(1);
const MIN_SIZE: u16 = 2;
const MAX_SIZE: u16 = 1000;

struct Session {
    window: String,
    #[cfg(unix)]
    shell: Option<u32>,
    master: Option<Box<dyn MasterPty + Send>>,
    input: Input,
    output: Arc<Output>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

impl Session {
    fn end(mut self) {
        self.output.close();
        let _ = self.killer.kill();
        if let Some(master) = self.master.take() {
            close_console(master);
        }
    }
}

fn close_console(master: Box<dyn MasterPty + Send>) {
    if cfg!(windows) {
        let _ = std::thread::Builder::new()
            .name("terminal-close".into())
            .spawn(move || drop(master));
    }
}

/// The input of a terminal, written on its own thread. A terminal takes about 1 KB from a paste and then blocks the
/// write until the running program reads. On a thread of the app, a few keys more would stop all calls of the windows.
struct Input {
    queue: mpsc::Sender<String>,
    waiting: Arc<AtomicUsize>,
}

impl Input {
    fn start(mut writer: Box<dyn Write + Send>) -> Result<Self, String> {
        let (queue, queued) = mpsc::channel::<String>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let left = Arc::clone(&waiting);
        std::thread::Builder::new()
            .name("terminal-write".into())
            .spawn(move || {
                for data in queued {
                    let written = writer
                        .write_all(data.as_bytes())
                        .and_then(|()| writer.flush());
                    left.fetch_sub(data.len(), Ordering::Relaxed);
                    if written.is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| format!("terminal: {error}"))?;
        Ok(Self { queue, waiting })
    }

    fn send(&self, data: &str) -> Result<(), String> {
        if self.waiting.load(Ordering::Relaxed) + data.len() > MAX_WAITING_INPUT {
            return Err("terminal: the program does not read its input".to_owned());
        }
        self.waiting.fetch_add(data.len(), Ordering::Relaxed);
        self.queue
            .send(data.to_owned())
            .map_err(|_| "terminal: the session is closed".to_owned())
    }
}

/// The output that the page has not shown yet. A program writes much faster than a page shows: without a stop, the
/// output waits in the event queue of the window, where the memory grows and all other news of the app comes after it.
#[derive(Default)]
struct Output {
    waiting: Mutex<Waiting>,
    changed: Condvar,
}

#[derive(Default)]
struct Waiting {
    units: usize,
    /// What a page that sleeps may leave unshown, more than `PAUSE_OUTPUT`.
    grace: usize,
    closed: bool,
}

impl Output {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sent(&self, data: &str) {
        self.lock().units += data.encode_utf16().count();
    }

    fn shown(&self, units: usize) {
        let mut waiting = self.lock();
        waiting.units = waiting.units.saturating_sub(units);
        self.changed.notify_all();
    }

    fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }

    /// Waits until the page has shown most of the output; false when the terminal is closed. The page of a hidden
    /// window can sleep: then the program gets `PAUSE_OUTPUT` more each second, until `MAX_WAITING_OUTPUT`.
    fn has_room(&self) -> bool {
        let mut waiting = self.lock();
        if waiting.units > PAUSE_OUTPUT + waiting.grace {
            while waiting.units > RESUME_OUTPUT && !waiting.closed {
                let before = waiting.units;
                let (next, wait) = self
                    .changed
                    .wait_timeout(waiting, PAGE_SLEEPS)
                    .unwrap_or_else(PoisonError::into_inner);
                waiting = next;
                if wait.timed_out() && waiting.units == before && before < MAX_WAITING_OUTPUT {
                    waiting.grace = before;
                    return !waiting.closed;
                }
            }
            waiting.grace = 0;
        }
        !waiting.closed
    }
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Session>>> = LazyLock::new(Mutex::default);

fn sessions() -> MutexGuard<'static, HashMap<String, Session>> {
    SESSIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(unix)]
fn runs_a_command(shell: Option<u32>, master: &dyn MasterPty) -> bool {
    let foreground = master.process_group_leader().and_then(|leader| u32::try_from(leader).ok());
    shell.zip(foreground).is_some_and(|(shell, foreground)| shell != foreground)
}

#[cfg(unix)]
pub fn command_running() -> bool {
    sessions().values().any(|session| {
        session.master.as_deref().is_some_and(|master| runs_a_command(session.shell, master))
    })
}

#[cfg(not(unix))]
pub fn command_running() -> bool {
    false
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
        "terminal:shown" => {
            shown(label, &first);
            Ok(Value::Null)
        }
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
    for (name, left) in codebot_bridge::app_image::changes_for_programs() {
        match left {
            Some(left) => command.env(name, left),
            None => command.env_remove(name),
        }
    }
    let shell = shell_name(&command);
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|error| format!("terminal: {error}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|error| format!("terminal: {error}"))?;
    let input = Input::start(writer)?;
    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|error| format!("terminal: {error}"))?;
    drop(pair.slave);
    let killer = child.clone_killer();
    #[cfg(unix)]
    let shell_process = child.process_id();
    let output = Arc::new(Output::default());
    let id = format!("term-{}", uuid::Uuid::new_v4());
    sessions().insert(
        id.clone(),
        Session {
            window: label.to_owned(),
            #[cfg(unix)]
            shell: shell_process,
            master: Some(pair.master),
            input,
            output: Arc::clone(&output),
            killer,
        },
    );
    let (events, window, session) = (app.clone(), label.to_owned(), id.clone());
    let spawned = std::thread::Builder::new()
        .name("terminal-read".into())
        .spawn(move || {
            let ended = session.clone();
            let close = move || {
                let master = sessions().get_mut(&ended).and_then(|session| session.master.take());
                drop(master);
            };
            let code = follow(reader, child, &output, close, |data| {
                let event = json!({ "id": session, "data": data });
                crate::shell::emit_to_window(&events, &window, DATA, event).is_ok()
            });
            sessions().remove(&session);
            let _ = crate::shell::emit_to_window(
                &events,
                &window,
                EXIT,
                json!({ "id": session, "code": code }),
            );
        });
    if let Err(error) = spawned {
        if let Some(session) = sessions().remove(&id) {
            session.end();
        }
        return Err(format!("terminal: {error}"));
    }
    Ok(json!({ "id": id, "shell": shell, "cwd": cwd.to_string_lossy() }))
}

fn follow(
    mut reader: impl Read,
    mut child: Box<dyn Child + Send + Sync>,
    output: &Output,
    close: impl FnOnce() + Send + 'static,
    send: impl Fn(&str) -> bool,
) -> Option<u32> {
    if !cfg!(windows) {
        pump(&mut reader, output, send);
        return child.wait().map(|status| status.exit_code()).ok();
    }
    let waiter = std::thread::Builder::new()
        .name("terminal-wait".into())
        .spawn(move || {
            let code = child.wait().map(|status| status.exit_code()).ok();
            close();
            code
        });
    pump(&mut reader, output, send);
    let _ = std::io::copy(&mut reader, &mut std::io::sink());
    waiter.ok()?.join().ok().flatten()
}

fn pump(mut reader: impl Read, output: &Output, send: impl Fn(&str) -> bool) {
    let mut buffer = vec![0_u8; READ_CHUNK];
    let mut pending: Vec<u8> = Vec::new();
    while output.has_room() {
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
        output.sent(&data);
        if !send(&data) {
            break;
        }
    }
    if !pending.is_empty() {
        send(&String::from_utf8_lossy(&pending));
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
    with_session(label, input, |session| session.input.send(data))
}

/// The page has shown this much of the output. A terminal that has ended needs no answer.
fn shown(label: &str, input: &Value) {
    let units = input.get("length").and_then(Value::as_u64).unwrap_or(0);
    let _ = with_session(label, input, |session| {
        session
            .output
            .shown(usize::try_from(units).unwrap_or(usize::MAX));
        Ok(())
    });
}

fn resize(label: &str, input: &Value) -> Result<(), String> {
    let size = size_of(input)?;
    with_session(label, input, |session| {
        match &session.master {
            Some(master) => master
                .resize(size)
                .map_err(|error| format!("terminal: {error}")),
            None => Ok(()),
        }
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
    if let Some(session) = removed {
        session.end();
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
    for session in closed {
        session.end();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_long_paste_into_a_program_that_does_not_read_holds_nobody() {
        let size = PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 };
        let pair = native_pty_system().openpty(size).unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        let input = Input::start(pair.master.take_writer().unwrap()).unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", "sleep 2; echo \"[$(head -n 401 | tail -n 1)]\""]);
        let mut child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let output = std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = reader.read_to_end(&mut text);
            String::from_utf8_lossy(&text).into_owned()
        });

        let started = Instant::now();
        input.send(&"line\n".repeat(400)).unwrap();
        for _ in 0..20 {
            input.send("a").unwrap();
        }
        input.send("\n").unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "the paste waited for the program");

        child.wait().unwrap();
        drop(input);
        let output = output.join().unwrap();
        assert!(output.contains("[aaaaaaaaaaaaaaaaaaaa]"), "{output}");
    }

    /// A program that writes 8 MB as fast as it can; what the page got of it.
    fn flood(output: &Arc<Output>) -> (Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let got = Arc::new(AtomicUsize::new(0));
        let (output, received) = (Arc::clone(output), Arc::clone(&got));
        let program = std::thread::spawn(move || {
            pump(std::io::repeat(b'y').take(8 * 1024 * 1024), &output, |data| {
                received.fetch_add(data.len(), Ordering::SeqCst);
                true
            });
        });
        (got, program)
    }

    #[test]
    fn a_program_that_writes_a_lot_waits_for_the_page() {
        let output = Arc::new(Output::default());
        let (got, program) = flood(&output);
        std::thread::sleep(Duration::from_millis(300));
        let first = got.load(Ordering::SeqCst);
        assert!(first <= PAUSE_OUTPUT + READ_CHUNK, "{first} bytes wait for the page");

        let started = Instant::now();
        let mut shown = 0;
        while !program.is_finished() {
            let now = got.load(Ordering::SeqCst);
            output.shown(now - shown);
            shown = now;
            assert!(started.elapsed() < Duration::from_secs(20), "the program stays held");
            std::thread::sleep(Duration::from_millis(1));
        }
        program.join().unwrap();
        assert_eq!(got.load(Ordering::SeqCst), 8 * 1024 * 1024);
    }

    #[test]
    fn a_program_goes_on_slowly_while_the_page_sleeps_and_ends_with_its_terminal() {
        let output = Arc::new(Output::default());
        let (got, program) = flood(&output);
        std::thread::sleep(Duration::from_millis(300));
        let first = got.load(Ordering::SeqCst);
        std::thread::sleep(PAGE_SLEEPS);
        let later = got.load(Ordering::SeqCst);
        assert!(later > first && later <= first + PAUSE_OUTPUT + READ_CHUNK, "{first} bytes, then {later}");

        output.close();
        program.join().unwrap();
        assert!(got.load(Ordering::SeqCst) <= later + READ_CHUNK);
    }

    struct Stuck(mpsc::Receiver<()>);

    impl Write for Stuck {
        fn write(&mut self, _data: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.recv();
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_running_command_is_told_apart_from_a_waiting_shell() {
        let size = PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 };
        let pair = native_pty_system().openpty(size).unwrap();
        let mut writer = pair.master.take_writer().unwrap();
        let mut reader = pair.master.try_clone_reader().unwrap();
        std::thread::spawn(move || std::io::copy(&mut reader, &mut std::io::sink()));
        let mut command = CommandBuilder::new("/bin/bash");
        command.args(["--norc", "--noprofile", "-i"]);
        let mut child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let shell = child.process_id();
        let becomes = |wanted: bool| {
            (0..200).any(|_| {
                std::thread::sleep(Duration::from_millis(50));
                runs_a_command(shell, &*pair.master) == wanted
            })
        };
        assert!(becomes(false));
        writer.write_all(b"sleep 2\n").unwrap();
        assert!(becomes(true), "the command runs");
        assert!(becomes(false), "the shell waits again");
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn the_input_that_waits_has_a_limit() {
        let (program_ends, held) = mpsc::channel();
        let input = Input::start(Box::new(Stuck(held))).unwrap();
        let paste = "a".repeat(MAX_WRITE);
        for _ in 0..MAX_WAITING_INPUT / MAX_WRITE {
            input.send(&paste).unwrap();
        }
        assert!(input.send(&paste).is_err());
        drop(program_ends);
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(20);
    const CURSOR: &str = "\u{1b}[1;1R";

    struct Run {
        session: Arc<Mutex<Option<Session>>>,
        text: Arc<Mutex<String>>,
        code: mpsc::Receiver<Option<u32>>,
    }

    fn start(line: &str) -> Run {
        let size = PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 };
        let pair = native_pty_system().openpty(size).unwrap();
        let reader = pair.master.try_clone_reader().unwrap();
        let input = Input::start(pair.master.take_writer().unwrap()).unwrap();
        input.send(CURSOR).unwrap();
        let mut command = CommandBuilder::new("cmd.exe");
        command.args(["/d", "/c", line]);
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let output = Arc::new(Output::default());
        let session = Arc::new(Mutex::new(Some(Session {
            window: "main".to_owned(),
            master: Some(pair.master),
            input,
            output: Arc::clone(&output),
            killer: child.clone_killer(),
        })));
        let text = Arc::new(Mutex::new(String::new()));
        let (done, code) = mpsc::channel();
        let (ended, shown) = (Arc::clone(&session), Arc::clone(&text));
        std::thread::spawn(move || {
            let close = move || {
                let master = ended.lock().unwrap().as_mut().and_then(|session| session.master.take());
                drop(master);
            };
            let code = follow(reader, child, &output, close, |data| {
                shown.lock().unwrap().push_str(data);
                output.shown(data.encode_utf16().count());
                true
            });
            let _ = done.send(code);
        });
        Run { session, text, code }
    }

    #[test]
    fn a_shell_that_exits_ends_its_terminal() {
        let run = start("echo hello & exit 7");
        assert_eq!(run.code.recv_timeout(LIMIT), Ok(Some(7)));
        assert!(run.text.lock().unwrap().contains("hello"));
    }

    #[test]
    fn a_terminal_that_still_writes_closes_at_once() {
        let run = start("for /l %i in (1,0,2) do @echo hello");
        let started = std::time::Instant::now();
        while !run.text.lock().unwrap().contains("hello") {
            assert!(started.elapsed() < LIMIT, "no output");
            std::thread::sleep(Duration::from_millis(20));
        }
        let session = run.session.lock().unwrap().take().unwrap();
        let closing = std::time::Instant::now();
        session.end();
        assert!(closing.elapsed() < Duration::from_secs(1), "the close waited for the output");
        assert!(run.code.recv_timeout(LIMIT).is_ok());
    }
}
