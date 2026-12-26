use std::ffi::c_void;
use std::io::Error;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, FreeLibrary, HLOCAL, LocalFree, NO_ERROR, WAIT_TIMEOUT};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::EventLog::{DeregisterEventSource, EVENTLOG_INFORMATION_TYPE, EVENTLOG_WARNING_TYPE, REPORT_EVENT_TYPE, RegisterEventSourceW, ReportEventW};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
use windows::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    StartServiceCtrlDispatcherW,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::core::{BOOL, PCWSTR, PWSTR, s, w};

use super::before;
use super::caller::{caller_of, full_path, now};
use super::package::folder_of_the_app;
use super::pipe::Pipe;
use super::spawn::{Helper, start};
use super::update::{adopt, remove_leftovers};
use super::{Handle, allowed_now, code_of, installed_folder, people, wide};
use crate::protocol::{Answer, Command, VERSION};
use crate::rules::{Allowed, Caller, FOLDER_NAME, PIPE_NAME, Refusal, SERVICE_NAME, admit, may_see_console, pipe_access, plain_path};

const IDLE_PATIENCE: Duration = Duration::from_secs(60);
const HELLO_PATIENCE: Duration = Duration::from_secs(5);
const WRITE_PATIENCE: Duration = Duration::from_secs(5);
const REFUSAL_PATIENCE: Duration = Duration::from_secs(1);
const CHECK_PAUSE: Duration = Duration::from_millis(250);
const ATTENTION_PAUSE: Duration = Duration::from_secs(1);
const PIPE_BYTES: u32 = 64 * 1024;

static STATUS: OnceLock<usize> = OnceLock::new();
static CURRENT: Mutex<Option<Arc<Pipe>>> = Mutex::new(None);

pub(crate) fn note(kind: REPORT_EVENT_TYPE, text: &str) {
    let source = wide(FOLDER_NAME);
    let text = wide(text);
    unsafe {
        let Ok(log) = RegisterEventSourceW(None, PCWSTR(source.as_ptr())) else { return };
        let _ = ReportEventW(log, kind, 0, 1, None, 0, Some(&[PCWSTR(text.as_ptr())]), None);
        let _ = DeregisterEventSource(log);
    }
}

fn tell(state: SERVICE_STATUS_CURRENT_STATE) {
    let Some(handle) = STATUS.get() else { return };
    let running = state == SERVICE_RUNNING;
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if running { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWin32ExitCode: NO_ERROR.0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if running || state == SERVICE_STOPPED { 0 } else { 10_000 },
    };
    let _ = unsafe { SetServiceStatus(SERVICE_STATUS_HANDLE(*handle as *mut c_void), &status) };
}

unsafe extern "system" fn control(code: u32, _kind: u32, _data: *mut c_void, _context: *mut c_void) -> u32 {
    if code == SERVICE_CONTROL_STOP || code == SERVICE_CONTROL_SHUTDOWN {
        tell(SERVICE_STOP_PENDING);
        if let Some(pipe) = CURRENT.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            pipe.stop();
        }
    }
    NO_ERROR.0
}

unsafe extern "system" fn service_main(_count: u32, _words: *mut PWSTR) {
    let name = wide(SERVICE_NAME);
    let Ok(handle) = (unsafe { RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(control), None) }) else { return };
    let _ = STATUS.set(handle.0 as usize);
    tell(SERVICE_START_PENDING);
    if let Err(reason) = serve() {
        note(EVENTLOG_WARNING_TYPE, &format!("The lock screen part stopped: {reason}"));
    }
    tell(SERVICE_STOPPED);
}

pub(crate) fn run() -> ExitCode {
    let mut name = wide(SERVICE_NAME);
    let table = [SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(service_main) }, SERVICE_TABLE_ENTRYW::default()];
    match unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(3),
    }
}

fn make_pipe(user: &str, reach: Option<&str>) -> Result<Pipe, String> {
    let access = wide(&pipe_access(user, reach).ok_or("the recorded user is not valid")?);
    let name = wide(PIPE_NAME);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(access.as_ptr()), SDDL_REVISION_1, &mut descriptor, None) }.map_err(|error| code_of(&error))?;
    let attributes = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor.0, bInheritHandle: false.into() };
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BYTES,
            PIPE_BYTES,
            0,
            Some(&attributes),
        )
    };
    let failed = windows::core::Error::from_win32();
    let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
    if handle.is_invalid() {
        return Err(format!("the pipe was not made ({})", code_of(&failed)));
    }
    Pipe::new(Handle(handle)).map_err(|error| error.to_string())
}

fn serve() -> Result<(), String> {
    let mut allowed = allowed_now().ok_or("the record of the allowed app is missing or not valid")?;
    if let Some(folder) = installed_folder() {
        remove_leftovers(&folder);
    }
    // With access before sign-in, this service starts with Windows, stays, and runs the program for it.
    let reach = before::account();
    let pipe = Arc::new(make_pipe(&allowed.user, reach.as_deref())?);
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&pipe));
    tell(SERVICE_RUNNING);
    let ended = Arc::new(AtomicBool::new(false));
    if reach.is_some() {
        let (user, ended) = (allowed.user.clone(), Arc::clone(&ended));
        std::thread::spawn(move || before::watch(&user, &ended));
    }
    let patience = reach.is_none().then_some(IDLE_PATIENCE);
    loop {
        let handle = pipe.raw();
        let connected = pipe.wait(patience, |state| match unsafe { ConnectNamedPipe(handle, Some(state)) } {
            Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => {
                let _ = unsafe { windows::Win32::System::Threading::SetEvent((*state).hEvent) };
                Ok(())
            }
            other => other,
        });
        let updated = match connected {
            Ok(_) => connection(&pipe, &mut allowed, reach.as_deref()),
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut || error.kind() == std::io::ErrorKind::ConnectionAborted => break,
            Err(_) => false,
        };
        let _ = unsafe { DisconnectNamedPipe(handle) };
        if updated {
            break;
        }
    }
    ended.store(true, Ordering::SeqCst);
    CURRENT.lock().unwrap_or_else(PoisonError::into_inner).take();
    Ok(())
}

fn refuse(pipe: &Pipe, reason: Refusal) {
    let _ = Answer::Refused(reason).write(&mut pipe.writer(REFUSAL_PATIENCE));
    let mut rest = [0u8; 64];
    let until = Instant::now() + REFUSAL_PATIENCE;
    while Instant::now() < until && std::io::Read::read(&mut pipe.reader(Some(REFUSAL_PATIENCE)), &mut rest).is_ok_and(|count| count > 0) {}
}

fn sees_console(allowed: &Allowed, caller: &Caller, client: Client) -> Result<u32, Refusal> {
    let console = people::console();
    if client == Client::BeforeSignIn {
        return console.session.filter(|_| before::wanted(&allowed.user)).ok_or(Refusal::OtherUser);
    }
    may_see_console(allowed, caller.session, people::session_disconnected(caller.session), &console)?;
    console.session.ok_or(Refusal::OtherUser)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Client {
    App,
    BeforeSignIn,
}

/// The program for access before sign-in: its own account, and its own file, which only administrators can change.
fn is_before_sign_in(caller: &Caller, reach: Option<&str>) -> bool {
    reach == Some(caller.user.as_str())
        && caller.older_than_connection
        && before::program().and_then(|program| full_path(&program)).is_some_and(|program| program.eq_ignore_ascii_case(&plain_path(&caller.program)))
}

enum Admission {
    Admitted,
    Updated,
    Refused(Refusal),
}

fn check(allowed: &mut Allowed, caller: &Caller) -> Admission {
    let Some(app_folder) = std::path::Path::new(&allowed.app).parent() else { return Admission::Refused(Refusal::Failed) };
    let folder = folder_of_the_app(app_folder);
    let release = match admit(allowed, caller, folder.package.as_ref(), folder.has_libraries) {
        Ok(Some(release)) => release,
        Ok(None) => return Admission::Admitted,
        Err(reason) => return Admission::Refused(reason),
    };
    match adopt(allowed, release, &caller.hash, caller.publisher.as_deref()) {
        Ok((next, replaced)) => {
            if next != *allowed {
                note(EVENTLOG_INFORMATION_TYPE, &format!("The lock screen part accepted version {} of the app.", release.version.text()));
            }
            *allowed = next;
            if replaced { Admission::Updated } else { Admission::Admitted }
        }
        Err(reason) => {
            note(EVENTLOG_WARNING_TYPE, &format!("The lock screen part did not update itself: {reason}"));
            Admission::Refused(Refusal::Failed)
        }
    }
}

fn connection(pipe: &Arc<Pipe>, allowed: &mut Allowed, reach: Option<&str>) -> bool {
    let Some((caller, process)) = caller_of(pipe.raw(), now()) else {
        note(EVENTLOG_WARNING_TYPE, "A program was refused: Windows did not name it.");
        refuse(pipe, Refusal::OtherProgram);
        return false;
    };
    if is_before_sign_in(&caller, reach) {
        session(pipe, allowed, &caller, &process, Client::BeforeSignIn);
        return false;
    }
    match check(allowed, &caller) {
        Admission::Admitted => session(pipe, allowed, &caller, &process, Client::App),
        Admission::Updated => {
            note(EVENTLOG_INFORMATION_TYPE, "The lock screen part updated itself and starts again.");
            refuse(pipe, Refusal::Restarting);
            return true;
        }
        Admission::Refused(reason) => {
            note(EVENTLOG_WARNING_TYPE, &format!("A program was refused ({reason:?}): {}", caller.program));
            refuse(pipe, reason);
        }
    }
    false
}

fn session(pipe: &Arc<Pipe>, allowed: &Allowed, caller: &Caller, process: &Handle, client: Client) {
    match Command::read(&mut pipe.reader(Some(HELLO_PATIENCE))) {
        Ok(Command::Hello(VERSION)) => {}
        Ok(_) => return refuse(pipe, Refusal::OtherVersion),
        Err(_) => return,
    }
    let session = match sees_console(allowed, caller, client) {
        Ok(session) => session,
        Err(reason) => return refuse(pipe, reason),
    };
    if Answer::Ready(VERSION).write(&mut pipe.writer(WRITE_PATIENCE)).is_err() {
        return;
    }
    note(EVENTLOG_INFORMATION_TYPE, "Remote control of the lock screen or an admin prompt started.");
    let (events, incoming) = channel();
    std::thread::scope(|scope| {
        let commands = events.clone();
        scope.spawn(move || read_commands(pipe, &commands));
        let ended = Relay { pipe, allowed, caller, client, session, helper: None, number: 0, events, attention: None }.run(&incoming, process);
        if let Some(reason) = ended {
            let _ = Answer::Refused(reason).write(&mut pipe.writer(REFUSAL_PATIENCE));
        }
        let _ = unsafe { DisconnectNamedPipe(pipe.raw()) };
    });
    note(EVENTLOG_INFORMATION_TYPE, "Remote control of the lock screen or an admin prompt ended.");
}

enum Event {
    Command(Result<Command, Error>),
    Helper(u32, Option<Answer>),
}

fn read_commands(pipe: &Pipe, events: &Sender<Event>) {
    loop {
        let command = Command::read(&mut pipe.reader(None));
        let last = command.is_err();
        if events.send(Event::Command(command)).is_err() || last {
            return;
        }
    }
}

struct Relay<'a> {
    pipe: &'a Pipe,
    allowed: &'a Allowed,
    caller: &'a Caller,
    client: Client,
    session: u32,
    helper: Option<Helper>,
    number: u32,
    events: Sender<Event>,
    attention: Option<Instant>,
}

impl Relay<'_> {
    fn run(mut self, incoming: &Receiver<Event>, process: &Handle) -> Option<Refusal> {
        let mut checked = Instant::now();
        loop {
            match incoming.recv_timeout(CHECK_PAUSE) {
                Ok(Event::Command(Ok(command))) => {
                    if !self.take(&command) {
                        return None;
                    }
                }
                Ok(Event::Command(Err(_))) | Err(RecvTimeoutError::Disconnected) => return None,
                Ok(Event::Helper(number, answer)) if number == self.number && self.helper.is_some() => {
                    let answer = answer.unwrap_or(Answer::Gone);
                    if matches!(answer, Answer::Gone) {
                        self.helper = None;
                    }
                    if answer.write(&mut self.pipe.writer(WRITE_PATIENCE)).is_err() {
                        return None;
                    }
                }
                Ok(Event::Helper(..)) | Err(RecvTimeoutError::Timeout) => {}
            }
            if checked.elapsed() >= CHECK_PAUSE {
                checked = Instant::now();
                if unsafe { WaitForSingleObject(process.0, 0) } != WAIT_TIMEOUT {
                    return None;
                }
                match sees_console(self.allowed, self.caller, self.client) {
                    Ok(session) if session == self.session => {}
                    Ok(session) => {
                        self.session = session;
                        self.helper = None;
                        if Answer::Gone.write(&mut self.pipe.writer(WRITE_PATIENCE)).is_err() {
                            return None;
                        }
                    }
                    Err(reason) => return Some(reason),
                }
            }
        }
    }

    fn take(&mut self, command: &Command) -> bool {
        match command {
            Command::Hello(_) => false,
            Command::SecureAttention => {
                if self.attention.is_none_or(|at| at.elapsed() >= ATTENTION_PAUSE) {
                    self.attention = Some(Instant::now());
                    secure_attention();
                }
                true
            }
            Command::Watch { .. } => {
                if self.helper.is_none() && !self.start_helper() {
                    return Answer::Gone.write(&mut self.pipe.writer(WRITE_PATIENCE)).is_ok();
                }
                self.pass(command);
                true
            }
            Command::Input(_) | Command::Release | Command::Seen => {
                self.pass(command);
                true
            }
        }
    }

    fn pass(&mut self, command: &Command) {
        if let Some(helper) = &mut self.helper
            && command.write(&mut helper.to).is_err()
        {
            self.helper = None;
        }
    }

    fn start_helper(&mut self) -> bool {
        let Ok(program) = std::env::current_exe() else { return false };
        match start(&program, self.session) {
            Ok(mut helper) => {
                self.number += 1;
                let (number, events) = (self.number, self.events.clone());
                let Some(mut from) = helper.from.take() else { return false };
                std::thread::spawn(move || {
                    while let Ok(answer) = Answer::read(&mut from) {
                        if events.send(Event::Helper(number, Some(answer))).is_err() {
                            return;
                        }
                    }
                    let _ = events.send(Event::Helper(number, None));
                });
                self.helper = Some(helper);
                true
            }
            Err(error) => {
                note(EVENTLOG_WARNING_TYPE, &format!("The helper for the secure desktop did not start ({}).", code_of(&error)));
                false
            }
        }
    }
}

fn secure_attention() {
    type SendSas = unsafe extern "system" fn(BOOL);
    unsafe {
        let Ok(library) = LoadLibraryExW(w!("sas.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
            note(EVENTLOG_WARNING_TYPE, "Ctrl+Alt+Del was not sent: sas.dll is missing.");
            return;
        };
        if let Some(found) = GetProcAddress(library, s!("SendSAS")) {
            let send: SendSas = std::mem::transmute::<unsafe extern "system" fn() -> isize, SendSas>(found);
            send(false.into());
        }
        let _ = FreeLibrary(library);
    }
}
