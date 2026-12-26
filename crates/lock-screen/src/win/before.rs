//! The system side of access before sign-in: the setup of the second service, and the watch that runs it only while
//! nobody is signed in.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_SERVICE_ALREADY_RUNNING, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::CreateDirectoryW;
use windows::Win32::System::RemoteDesktop::{WTS_SESSION_INFOW, WTSEnumerateSessionsW, WTSFreeMemory, WTSQueryUserToken};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, ControlService, CreateServiceW, DeleteService, ENUM_SERVICE_TYPE, QueryServiceStatus, SERVICE_ALL_ACCESS,
    SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO, SERVICE_CONFIG_SERVICE_SID_INFO, SERVICE_CONTROL_STOP, SERVICE_DEMAND_START,
    SERVICE_DESCRIPTIONW, SERVICE_ERROR, SERVICE_ERROR_NORMAL, SERVICE_NO_CHANGE, SERVICE_REQUIRED_PRIVILEGES_INFOW, SERVICE_SID_INFO, SERVICE_SID_TYPE_UNRESTRICTED,
    SERVICE_START_TYPE, SERVICE_STATUS, SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS, StartServiceW,
};
use windows::core::{PCWSTR, PWSTR};

use super::install::{Service, failed, manager, open, protect, stop};
use super::package::{bytes_of, folder_of_the_app, open_plain, read_program};
use super::people::{console, sid_of_name, user_of_token};
use super::{Handle, allowed_now, code_of, installed_folder, wide};
use crate::before_sign_in::{
    ACCOUNT, FOLDER, PROGRAM, RECORD_BYTES, RECORD_FILE, SERVICE_NAME, STAMP_FILE, STATE_FOLDER, folder_access, may_install, may_run, record_digest, stamp, state_access,
};

const WATCH_PAUSE: Duration = Duration::from_secs(2);
/// After the program ended by itself (a damaged record, a crash), so that it does not start and write to the event
/// log every two seconds.
const RESTART_PAUSE: Duration = Duration::from_secs(30);

pub(crate) fn folder() -> Option<PathBuf> {
    installed_folder().map(|folder| folder.join(FOLDER))
}

pub(crate) fn program() -> Option<PathBuf> {
    installed_folder().map(|folder| folder.join(PROGRAM))
}

/// For the system and administrators: only they can look into the folder.
pub(crate) fn on() -> bool {
    folder().is_some_and(|folder| folder.join(RECORD_FILE).is_file()) && program().is_some_and(|program| program.is_file())
}

/// The account of the second service, while the part is on.
pub(crate) fn account() -> Option<String> {
    on().then(|| sid_of_name(ACCOUNT)).flatten()
}

fn has_session(user: &str) -> bool {
    let mut sessions: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut count = 0u32;
    // Without the list, the owner counts as signed in: the program then stays off.
    if unsafe { WTSEnumerateSessionsW(None, 0, 1, &mut sessions, &mut count) }.is_err() || sessions.is_null() {
        return true;
    }
    let found = unsafe { std::slice::from_raw_parts(sessions, count as usize) }.iter().any(|session| {
        let mut token = Default::default();
        unsafe { WTSQueryUserToken(session.SessionId, &mut token) }.is_ok() && user_of_token(Handle(token).0).as_deref() == Some(user)
    });
    unsafe { WTSFreeMemory(sessions.cast()) };
    found
}

pub(crate) fn wanted(user: &str) -> bool {
    may_run(&console(), has_session(user))
}

fn set_running(running: bool, started: &mut Option<Instant>) {
    if !running {
        *started = None;
    }
    let Ok(manager) = manager() else { return };
    let Ok(Some(service)) = open_named(&manager) else { return };
    let mut status = SERVICE_STATUS::default();
    if unsafe { QueryServiceStatus(service.0, &mut status) }.is_err() {
        return;
    }
    let stopped = status.dwCurrentState == SERVICE_STOPPED;
    if running && stopped {
        if started.is_some_and(|at| at.elapsed() < RESTART_PAUSE) {
            return;
        }
        *started = Some(Instant::now());
        if let Err(error) = unsafe { StartServiceW(service.0, None) }
            && error.code() != ERROR_SERVICE_ALREADY_RUNNING.to_hresult()
        {
            warn(&format!("The program for access before sign-in did not start ({}).", code_of(&error)));
        }
    } else if !running && !stopped {
        let _ = unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) };
    }
}

fn warn(text: &str) {
    super::service::note(windows::Win32::System::EventLog::EVENTLOG_WARNING_TYPE, text);
}

/// Runs in the system service until it ends.
pub(crate) fn watch(user: &str, ended: &AtomicBool) {
    let mut started = None;
    while !ended.load(Ordering::SeqCst) {
        set_running(wanted(user), &mut started);
        std::thread::sleep(WATCH_PAUSE);
    }
}

fn open_named(manager: &Service) -> Result<Option<Service>, String> {
    super::install::open_service(manager, SERVICE_NAME)
}

/// A folder that did not exist before, with its access list from the first moment.
fn make_folder(folder: &Path, access: &str) -> Result<(), String> {
    match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(format!("the old folder was not removed: {error}")),
        _ => {}
    }
    let access = wide(access);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(access.as_ptr()), SDDL_REVISION_1, &mut descriptor, None) }.map_err(failed("the access list was not made"))?;
    let attributes = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor.0, bInheritHandle: false.into() };
    let path = wide(&folder.to_string_lossy());
    let made = unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&attributes)) };
    let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
    made.map_err(failed("the folder was not made"))
}

fn start_type(service: &Service, kind: SERVICE_START_TYPE) -> Result<(), String> {
    unsafe { ChangeServiceConfigW(service.0, ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE), kind, SERVICE_ERROR(SERVICE_NO_CHANGE), None, None, None, None, None, None, None) }
        .map_err(failed("the start of the service was not changed"))
}

/// The second service: its own account, no other privilege than to walk folders.
fn make_service(manager: &Service, program: &Path) -> Result<Service, String> {
    if let Some(old) = open_named(manager)? {
        stop(&old)?;
        unsafe { DeleteService(old.0) }.map_err(failed("the old service was not removed"))?;
    }
    let (name, label, account) = (wide(SERVICE_NAME), wide("CodeBot access before sign-in"), wide(ACCOUNT));
    let line = wide(&format!("\"{}\" service", program.display()));
    let until = Instant::now() + Duration::from_secs(20);
    let service = loop {
        let made = unsafe {
            CreateServiceW(
                manager.0,
                PCWSTR(name.as_ptr()),
                PCWSTR(label.as_ptr()),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_DEMAND_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR(line.as_ptr()),
                None,
                None,
                None,
                PCWSTR(account.as_ptr()),
                None,
            )
        };
        match made {
            Ok(service) => break Service(service),
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(200)),
            Err(error) => return Err(failed("the service was not made")(error)),
        }
    };
    let sid = SERVICE_SID_INFO { dwServiceSidType: SERVICE_SID_TYPE_UNRESTRICTED };
    unsafe { ChangeServiceConfig2W(service.0, SERVICE_CONFIG_SERVICE_SID_INFO, Some((&raw const sid).cast())) }.map_err(failed("the account of the service was not set"))?;
    let mut privileges = wide("SeChangeNotifyPrivilege");
    privileges.push(0);
    let required = SERVICE_REQUIRED_PRIVILEGES_INFOW { pmszRequiredPrivileges: PWSTR(privileges.as_mut_ptr()) };
    unsafe { ChangeServiceConfig2W(service.0, SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO, Some((&raw const required).cast())) }.map_err(failed("the rights of the service were not set"))?;
    let mut text = wide("Keeps this PC reachable for the owner of CodeBot while nobody is signed in. It shows the sign-in screen and takes the mouse and the keyboard, nothing else.");
    let description = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(text.as_mut_ptr()) };
    let _ = unsafe { ChangeServiceConfig2W(service.0, SERVICE_CONFIG_DESCRIPTION, Some((&raw const description).cast())) };
    Ok(service)
}

/// The record that the app wrote for this approval. `digest` came with the request: a file that another program
/// changed before or during the Windows prompt is refused.
pub(crate) fn record_of(file: &Path, digest: &str) -> Result<Vec<u8>, String> {
    let bytes = open_plain(file).and_then(|file| bytes_of(&file, RECORD_BYTES as u64)).ok_or("the record was not read")?;
    if record_digest(&bytes) != digest {
        return Err("the record is not the one that the app wrote".into());
    }
    Ok(bytes)
}

/// Turns the part on. The lock screen part must be on already. The program comes from the folder of the recorded app;
/// with a signed release, only the listed program is taken.
pub(crate) fn enroll(bytes: &[u8], app_folder: &Path) -> Result<(), String> {
    let allowed = allowed_now().ok_or("turn on access while the computer is locked first")?;
    let installed = installed_folder().ok_or("the Program Files folder was not found")?;
    let record_stamp = stamp(bytes).ok_or("the record is not valid")?;
    let program_bytes = read_program(&app_folder.join(PROGRAM)).ok_or("the program for access before sign-in was not read")?;
    let package = folder_of_the_app(app_folder).package;
    if !may_install(allowed.floor, package.as_ref().map(|package| &package.release), &program_bytes) {
        return Err("the program for access before sign-in is not the one of the release".into());
    }
    let manager = manager()?;
    withdraw()?;
    let target = installed.join(PROGRAM);
    std::fs::write(&target, program_bytes).map_err(|error| format!("the program was not copied: {error}"))?;
    make_service(&manager, &target)?;
    let account = sid_of_name(ACCOUNT).ok_or("the account of the service was not found")?;
    let folder = installed.join(FOLDER);
    make_folder(&folder, &folder_access(&account).ok_or("the account is not valid")?)?;
    make_folder(&folder.join(STATE_FOLDER), &state_access(&account).ok_or("the account is not valid")?)?;
    std::fs::write(folder.join(RECORD_FILE), bytes).map_err(|error| format!("the record was not written: {error}"))?;
    std::fs::write(installed.join(STAMP_FILE), record_stamp).map_err(|error| format!("the stamp was not written: {error}"))?;
    let system = open(&manager)?.ok_or("the lock screen service is missing")?;
    stop(&system)?;
    protect(&system, &allowed.user, Some(&account))?;
    start_type(&system, SERVICE_AUTO_START)?;
    unsafe { StartServiceW(system.0, None) }.map_err(failed("the lock screen service did not start"))
}

/// Whether anything of the part is on this computer.
pub(crate) fn present() -> bool {
    installed_folder().is_some_and(|installed| [FOLDER, PROGRAM, STAMP_FILE].iter().any(|name| installed.join(name).exists()))
        || manager().is_ok_and(|manager| !matches!(open_named(&manager), Ok(None)))
}

/// Turns the part off and removes its service, record and program.
pub(crate) fn withdraw() -> Result<(), String> {
    let installed = installed_folder().ok_or("the Program Files folder was not found")?;
    let manager = manager()?;
    // The record goes first: without it the system service starts nothing, also when a later step fails.
    match std::fs::remove_dir_all(installed.join(FOLDER)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(format!("the record was not removed: {error}")),
        _ => {}
    }
    if let Some(system) = open(&manager)? {
        stop(&system)?;
        if let Some(allowed) = allowed_now() {
            protect(&system, &allowed.user, None)?;
        }
        start_type(&system, SERVICE_DEMAND_START)?;
    }
    if let Some(service) = open_named(&manager)? {
        stop(&service)?;
        unsafe { DeleteService(service.0) }.map_err(failed("the service was not removed"))?;
    }
    for name in [PROGRAM, STAMP_FILE] {
        let path = installed.join(name);
        let until = Instant::now() + Duration::from_secs(20);
        while path.exists() && std::fs::remove_file(&path).is_err() {
            if Instant::now() > until {
                return Err(format!("{name} was not removed"));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    Ok(())
}
