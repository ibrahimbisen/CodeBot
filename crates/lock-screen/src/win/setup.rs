use std::path::{Path, PathBuf};
use std::process::ExitCode;

use windows::Win32::Foundation::{ERROR_CANCELLED, WAIT_OBJECT_0};
use windows::Win32::System::Services::{CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, SERVICE_START};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{PCWSTR, w};
use crate::before_sign_in::{PROGRAM, STAMP_FILE, record_digest};

use super::caller::full_path;
use super::package::{folder_of_the_app, open_plain, program_hash};
use super::update::installed_hash;
use super::people::own_user;
use super::signature::{hash_of, publisher_of};
use super::{Handle, Link, allowed_now, code_of, installed_folder, installed_program, wide};
use crate::rules::{APP_PROGRAM, Allowed, Caller, Proof, SERVICE_NAME, SERVICE_PROGRAM, admit};

const CHANGE_PATIENCE_MS: u32 = 120_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Unsupported,
    Off,
    On,
    Update,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupError {
    Declined,
    Failed(String),
}

fn own_paths() -> Option<(PathBuf, PathBuf)> {
    let app = std::env::current_exe().ok()?;
    let service = app.with_file_name(SERVICE_PROGRAM);
    Some((app, service))
}

fn service_exists() -> bool {
    let name = wide(SERVICE_NAME);
    unsafe {
        let Ok(manager) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) else { return false };
        let service = OpenServiceW(manager, PCWSTR(name.as_ptr()), SERVICE_START);
        let _ = CloseServiceHandle(manager);
        match service {
            Ok(service) => {
                let _ = CloseServiceHandle(service);
                true
            }
            Err(_) => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    Unsupported,
    Off,
    Ready,
    Behind,
    Manual,
}

fn own_caller(app: &Path, user: &str) -> Option<Caller> {
    Some(Caller {
        user: user.to_string(),
        program: full_path(app)?,
        hash: hash_of(app)?,
        listed: program_hash(&open_plain(Path::new(&full_path(app)?))?)?,
        publisher: publisher_of(app),
        session: 0,
        session_disconnected: false,
        older_than_connection: true,
    })
}

fn updating_helper(allowed: &Allowed, app: &Path) -> Option<Found> {
    let caller = own_caller(app, &allowed.user)?;
    let folder = folder_of_the_app(Path::new(&allowed.app).parent()?);
    let installed = installed_hash()?;
    Some(match admit(allowed, &caller, folder.package.as_ref(), folder.has_libraries) {
        Ok(Some(release)) => {
            let current = allowed.proves(&caller.program, &caller.hash, caller.publisher.as_deref()).is_ok() && release.hash_of(SERVICE_PROGRAM) == Some(installed.as_str());
            if current { Found::Ready } else { Found::Behind }
        }
        Ok(None) if program_hash(&open_plain(&app.with_file_name(SERVICE_PROGRAM))?)? == installed => Found::Ready,
        _ => Found::Manual,
    })
}

fn found() -> Found {
    let Some((app, service)) = own_paths().filter(|(_, service)| service.is_file()) else { return Found::Unsupported };
    let Some(allowed) = allowed_now().filter(|allowed| Some(&allowed.user) == own_user().as_ref()) else { return Found::Off };
    if !service_exists() {
        return Found::Off;
    }
    if allowed.floor.is_some() {
        return updating_helper(&allowed, &app).unwrap_or(Found::Manual);
    }
    let publisher = matches!(allowed.proof, Proof::Publisher(_)).then(|| publisher_of(&app)).flatten();
    let proven = full_path(&app).zip(hash_of(&app)).is_some_and(|(path, hash)| allowed.proves(&path, &hash, publisher.as_deref()).is_ok());
    let same_service = installed_program().and_then(|installed| hash_of(&installed)).is_some_and(|installed| Some(installed) == hash_of(&service));
    if proven && same_service { Found::Ready } else { Found::Manual }
}

pub fn state() -> State {
    match found() {
        Found::Unsupported => State::Unsupported,
        Found::Off => State::Off,
        Found::Ready | Found::Behind => State::On,
        Found::Manual => State::Update,
    }
}

pub fn wake() -> bool {
    if found() != Found::Behind {
        return true;
    }
    if let Ok(link) = Link::open() {
        link.close();
    }
    found() != Found::Behind
}

pub(crate) fn verify(folder: &Path) -> ExitCode {
    let checked = || {
        let folder = PathBuf::from(full_path(folder)?);
        let found = folder_of_the_app(&folder);
        let package = found.package?;
        let listed = |name: &str| program_hash(&open_plain(&folder.join(name))?).filter(|hash| package.release.hash_of(name) == Some(hash.as_str()));
        listed(APP_PROGRAM)?;
        listed(SERVICE_PROGRAM)?;
        listed(PROGRAM)?;
        package.libraries.iter().all(|(name, hash)| package.release.hash_of(name) == Some(hash.as_str())).then_some(())
    };
    if checked().is_some() { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

fn run_as_administrator(program: &Path, words: &str) -> Result<(), SetupError> {
    let program = wide(&program.to_string_lossy());
    let words = wide(words);
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: PCWSTR(words.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(error) = unsafe { ShellExecuteExW(&mut request) } {
        return Err(if error.code() == ERROR_CANCELLED.to_hresult() { SetupError::Declined } else { SetupError::Failed(code_of(&error)) });
    }
    let process = Handle(request.hProcess);
    if unsafe { WaitForSingleObject(process.0, CHANGE_PATIENCE_MS) } != WAIT_OBJECT_0 {
        return Err(SetupError::Failed("no answer in time".into()));
    }
    let mut code = 0u32;
    unsafe { GetExitCodeProcess(process.0, &mut code) }.map_err(|error| SetupError::Failed(code_of(&error)))?;
    if code == 0 { Ok(()) } else { Err(SetupError::Failed(format!("exit code {code}"))) }
}

pub fn change(enabled: bool) -> Result<State, SetupError> {
    let (_, service) = own_paths().filter(|(_, service)| service.is_file()).ok_or_else(|| SetupError::Failed("the service program is missing".into()))?;
    if enabled {
        run_as_administrator(&service, "install")?;
    } else {
        let installed = installed_program().filter(|program| program.is_file()).unwrap_or(service);
        run_as_administrator(&installed, "remove")?;
    }
    Ok(state())
}

/// Access before sign-in, as the user sees it. `stamp`: [`crate::before_sign_in::Record::stamp`] of the server now.
pub fn before_sign_in_state(stamp: Option<&str>) -> State {
    let own = own_paths().map(|(app, _)| app.with_file_name(PROGRAM));
    if !own.is_some_and(|program| program.is_file()) || !matches!(state(), State::On | State::Update) {
        return State::Unsupported;
    }
    let Some(folder) = installed_folder() else { return State::Unsupported };
    match std::fs::read_to_string(folder.join(STAMP_FILE)) {
        Err(_) => State::Off,
        Ok(installed) if stamp.is_none_or(|stamp| stamp == installed) && folder.join(PROGRAM).is_file() => State::On,
        Ok(_) => State::Update,
    }
}

/// Turns access before sign-in on with the record (its file and the bytes that the app wrote there), or off. Windows
/// asks for an administrator. The program that runs is the installed one, which only an administrator can change.
pub fn change_before_sign_in(record: Option<(&Path, &[u8])>) -> Result<(), SetupError> {
    let installed = installed_program().filter(|program| program.is_file()).ok_or_else(|| SetupError::Failed("the lock screen part is not installed".into()))?;
    match record {
        Some((file, bytes)) => {
            let file = file.to_str().filter(|file| !file.contains('"')).ok_or_else(|| SetupError::Failed("the path of the record is not text".into()))?;
            run_as_administrator(&installed, &format!("before-sign-in-on \"{file}\" {}", record_digest(bytes)))
        }
        None => run_as_administrator(&installed, "before-sign-in-off"),
    }
}
