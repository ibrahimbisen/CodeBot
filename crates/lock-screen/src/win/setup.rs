use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_CANCELLED, WAIT_OBJECT_0};
use windows::Win32::System::Services::{CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, SERVICE_START};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{PCWSTR, w};

use super::caller::full_path;
use super::people::own_user;
use super::signature::{hash_of, publisher_of};
use super::{Handle, allowed_now, code_of, installed_program, wide};
use crate::rules::{Proof, SERVICE_NAME, SERVICE_PROGRAM};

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

pub fn state() -> State {
    let Some((app, service)) = own_paths().filter(|(_, service)| service.is_file()) else { return State::Unsupported };
    let Some(allowed) = allowed_now().filter(|allowed| Some(&allowed.user) == own_user().as_ref()) else { return State::Off };
    if !service_exists() {
        return State::Off;
    }
    let publisher = matches!(allowed.proof, Proof::Publisher(_)).then(|| publisher_of(&app)).flatten();
    let proven = full_path(&app).zip(hash_of(&app)).is_some_and(|(path, hash)| allowed.proves(&path, &hash, publisher.as_deref()).is_ok());
    let same_service = installed_program().and_then(|installed| hash_of(&installed)).is_some_and(|installed| Some(installed) == hash_of(&service));
    if proven && same_service { State::On } else { State::Update }
}

fn run_as_administrator(program: &Path, word: PCWSTR) -> Result<(), SetupError> {
    let program = wide(&program.to_string_lossy());
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: word,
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
        run_as_administrator(&service, w!("install"))?;
    } else {
        let installed = installed_program().filter(|program| program.is_file()).unwrap_or(service);
        run_as_administrator(&installed, w!("remove"))?;
    }
    Ok(state())
}
