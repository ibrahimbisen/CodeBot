#![allow(unsafe_code)]

use std::ffi::c_void;
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};

use codebot_before_sign_in::screen::SignInScreen;
use codebot_before_sign_in::serve::serve;
use codebot_lock_screen::before_sign_in::{FOLDER, RECORD_FILE, Record, SERVICE_NAME};
use codebot_lock_screen::host::SecureScreen;
use tokio::sync::Notify;
use windows::Win32::Foundation::NO_ERROR;
use windows::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    StartServiceCtrlDispatcherW,
};
use windows::core::{PCWSTR, PWSTR};

static STATUS: OnceLock<usize> = OnceLock::new();
static STOP: OnceLock<Arc<Notify>> = OnceLock::new();

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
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
        if let Some(stop) = STOP.get() {
            stop.notify_one();
        }
    }
    NO_ERROR.0
}

fn host() -> Result<(), String> {
    let folder = std::env::current_exe().map_err(|error| error.to_string())?.with_file_name(FOLDER);
    let bytes = std::fs::read(folder.join(RECORD_FILE)).map_err(|error| format!("the record was not read: {error}"))?;
    let record = Record::from_bytes(&bytes).ok_or("the record is not valid")?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|error| error.to_string())?;
    let stop = Arc::clone(STOP.get_or_init(Arc::default));
    runtime.block_on(async {
        codebot_screen_windows::make_dpi_aware();
        // The sign on the sign-in screen: a person at the PC ends the remote control, and this host with it until
        // the service starts again.
        let clicked = Arc::clone(&stop);
        let secure = Arc::new(SecureScreen::new(Arc::new(move || clicked.notify_one())));
        let screen = Arc::new(SignInScreen { secure, computer: codebot_screen_windows::computer_name() });
        serve(record, screen, folder.clone(), async move { stop.notified().await }).await
    })
}

unsafe extern "system" fn service_main(_count: u32, _words: *mut PWSTR) {
    let name = wide(SERVICE_NAME);
    let Ok(handle) = (unsafe { RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(control), None) }) else { return };
    let _ = STATUS.set(handle.0 as usize);
    let _ = STOP.set(Arc::default());
    tell(SERVICE_RUNNING);
    if let Err(reason) = host() {
        tracing::warn!("Access before sign-in stopped: {reason}");
    }
    tell(SERVICE_STOPPED);
}

pub fn run() -> ExitCode {
    let mut name = wide(SERVICE_NAME);
    let table = [SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(service_main) }, SERVICE_TABLE_ENTRYW::default()];
    match unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(3),
    }
}
