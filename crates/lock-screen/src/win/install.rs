use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, ERROR_SERVICE_MARKED_FOR_DELETE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, REG_DWORD, REG_EXPAND_SZ, REG_VALUE_TYPE, RRF_RT_REG_DWORD, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE,
    SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE, SERVICE_ALL_ACCESS, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONTROL_STOP, SERVICE_DEMAND_START, SERVICE_DESCRIPTIONW,
    SERVICE_ERROR_NORMAL, SERVICE_STATUS, SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS, SetServiceObjectSecurity,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::{PCWSTR, PWSTR, w};

use super::caller::full_path;
use super::package::{folder_of_the_app, open_plain, program_hash};
use super::update::{remove_leftovers, write_record};
use super::people::{elevated, user_of_this_session};
use super::signature::{hash_of, publisher_of};
use super::{allowed_now, code_of, installed_folder, text_of, wide};
use crate::before_sign_in::RECORD_FILE;
use crate::release::Version;
use crate::rules::{ALLOWED_FILE, APP_PROGRAM, Allowed, FOLDER_NAME, Proof, SERVICE_NAME, SERVICE_PROGRAM, policy_after_removal, policy_with_services, service_access};

const STOP_PATIENCE: Duration = Duration::from_secs(20);
const POLICY_KEY: PCWSTR = w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System");
const POLICY_VALUE: PCWSTR = w!("SoftwareSASGeneration");
const LOG_FILE: &str = r"%SystemRoot%\System32\EventCreate.exe";

pub(crate) fn run(work: impl FnOnce() -> Result<(), String>) -> ExitCode {
    if !elevated() {
        return ExitCode::from(5);
    }
    match work() {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            super::service::note(windows::Win32::System::EventLog::EVENTLOG_WARNING_TYPE, &format!("The lock screen part was not changed: {reason}"));
            eprintln!("{reason}");
            ExitCode::from(1)
        }
    }
}

pub(crate) struct Service(pub SC_HANDLE);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

pub(crate) fn failed(what: &str) -> impl Fn(windows::core::Error) -> String {
    move |error| format!("{what} ({})", code_of(&error))
}

pub(crate) fn manager() -> Result<Service, String> {
    unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE) }.map(Service).map_err(failed("the service manager did not open"))
}

pub(crate) fn open(manager: &Service) -> Result<Option<Service>, String> {
    open_service(manager, SERVICE_NAME)
}

pub(crate) fn open_service(manager: &Service, name: &str) -> Result<Option<Service>, String> {
    let name = wide(name);
    match unsafe { OpenServiceW(manager.0, PCWSTR(name.as_ptr()), SERVICE_ALL_ACCESS) } {
        Ok(service) => Ok(Some(Service(service))),
        Err(error) if error.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
        Err(error) => Err(failed("the service did not open")(error)),
    }
}

pub(crate) fn stop(service: &Service) -> Result<(), String> {
    let mut status = SERVICE_STATUS::default();
    let _ = unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) };
    let until = Instant::now() + STOP_PATIENCE;
    while Instant::now() < until {
        unsafe { QueryServiceStatus(service.0, &mut status) }.map_err(failed("the state of the service was not read"))?;
        if status.dwCurrentState == SERVICE_STOPPED {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("the service did not stop".into())
}

fn policy() -> Option<u32> {
    let mut value = 0u32;
    let mut length = size_of::<u32>() as u32;
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, POLICY_KEY, POLICY_VALUE, RRF_RT_REG_DWORD, None, Some((&raw mut value).cast()), Some(&mut length)) }.is_ok().then_some(value)
}

fn set_value(key: PCWSTR, name: PCWSTR, kind: REG_VALUE_TYPE, data: *const c_void, length: usize) -> Result<(), String> {
    unsafe { RegSetKeyValueW(HKEY_LOCAL_MACHINE, key, name, kind.0, Some(data), length as u32) }.ok().map_err(failed("a registry value was not written"))
}

fn set_policy(value: Option<u32>) -> Result<(), String> {
    match value {
        Some(value) => set_value(POLICY_KEY, POLICY_VALUE, REG_DWORD, (&raw const value).cast(), size_of::<u32>()),
        None => {
            let _ = unsafe { RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, POLICY_KEY, POLICY_VALUE) };
            Ok(())
        }
    }
}

fn log_key() -> Vec<u16> {
    wide(&format!(r"SYSTEM\CurrentControlSet\Services\EventLog\Application\{FOLDER_NAME}"))
}

fn own_program() -> Result<PathBuf, String> {
    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    Ok(PathBuf::from(full_path(&program).ok_or("the path of this program was not read")?))
}

fn proof_of(app: &Path) -> Result<Proof, String> {
    match publisher_of(app) {
        Some(name) => Ok(Proof::Publisher(name)),
        None => hash_of(app).map(Proof::Hash).ok_or_else(|| "the app was not read".to_string()),
    }
}

pub(crate) fn protect(service: &Service, user: &str, reach: Option<&str>) -> Result<(), String> {
    let access = wide(&service_access(user, reach).ok_or("the user is not valid")?);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(access.as_ptr()), SDDL_REVISION_1, &mut descriptor, None) }.map_err(failed("the access list was not made"))?;
    let set = unsafe { SetServiceObjectSecurity(service.0, DACL_SECURITY_INFORMATION, descriptor) };
    let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
    set.map_err(failed("the access list was not set"))
}

fn make_service(manager: &Service, existing: Option<Service>, program: &Path) -> Result<Service, String> {
    let name = wide(SERVICE_NAME);
    let label = wide(FOLDER_NAME);
    let line = wide(&format!("\"{}\" service", program.display()));
    let (label, line) = (PCWSTR(label.as_ptr()), PCWSTR(line.as_ptr()));
    let service = match existing {
        Some(service) => {
            unsafe {
                ChangeServiceConfigW(service.0, SERVICE_WIN32_OWN_PROCESS, SERVICE_DEMAND_START, SERVICE_ERROR_NORMAL, line, None, None, None, w!("LocalSystem"), None, label)
            }
            .map_err(failed("the service was not changed"))?;
            service
        }
        None => {
            let until = Instant::now() + STOP_PATIENCE;
            loop {
                let made = unsafe {
                    CreateServiceW(
                        manager.0,
                        PCWSTR(name.as_ptr()),
                        label,
                        SERVICE_ALL_ACCESS,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_DEMAND_START,
                        SERVICE_ERROR_NORMAL,
                        line,
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                };
                match made {
                    Ok(service) => break Service(service),
                    Err(error) if [ERROR_SERVICE_MARKED_FOR_DELETE.to_hresult(), ERROR_SERVICE_EXISTS.to_hresult()].contains(&error.code()) && Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    Err(error) => return Err(failed("the service was not made")(error)),
                }
            }
        }
    };
    let mut text = wide("Lets the owner of this PC see and control the lock screen and the admin prompts in a CodeBot remote session. It starts only when a session needs it.");
    let description = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(text.as_mut_ptr()) };
    let _ = unsafe { ChangeServiceConfig2W(service.0, SERVICE_CONFIG_DESCRIPTION, Some((&raw const description).cast())) };
    Ok(service)
}

fn release_of(app: &Path) -> Option<Version> {
    let listed = program_hash(&open_plain(app)?)?;
    let package = folder_of_the_app(app.parent()?).package?;
    (package.release.hash_of(APP_PROGRAM) == Some(listed.as_str())).then_some(package.release.version)
}

pub(crate) fn install() -> Result<(), String> {
    let own = own_program()?;
    let folder = installed_folder().ok_or("the Program Files folder was not found")?;
    if own.parent().is_some_and(|parent| parent == folder) {
        return Err("start the installation from the folder of the app".into());
    }
    let app = own.with_file_name(APP_PROGRAM);
    let user = user_of_this_session().ok_or("the Windows user of this session was not found")?;
    let allowed_user = allowed_now().map(|known| known.user);
    let earlier = allowed_now().map_or_else(policy, |known| known.earlier_policy);
    let app = PathBuf::from(full_path(&app).ok_or("the app was not found")?);
    let floor = Some(release_of(&app).unwrap_or_default());
    let allowed = Allowed { user: user.clone(), app: app.to_str().ok_or("the path of the app is not text")?.to_string(), proof: proof_of(&app)?, floor, earlier_policy: earlier };
    let manager = manager()?;
    let existing = open(&manager)?;
    if let Some(service) = &existing {
        stop(service)?;
    }
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let program = folder.join(SERVICE_PROGRAM);
    let until = Instant::now() + STOP_PATIENCE;
    while let Err(error) = std::fs::copy(&own, &program) {
        if Instant::now() > until {
            return Err(format!("the program was not copied: {error}"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    write_record(&folder, &allowed)?;
    let log = log_key();
    let messages = wide(LOG_FILE);
    set_value(PCWSTR(log.as_ptr()), w!("EventMessageFile"), REG_EXPAND_SZ, messages.as_ptr().cast(), messages.len() * 2)?;
    let kinds = 7u32;
    set_value(PCWSTR(log.as_ptr()), w!("TypesSupported"), REG_DWORD, (&raw const kinds).cast(), size_of::<u32>())?;
    set_policy(Some(policy_with_services(earlier)))?;
    let service = make_service(&manager, existing, &program)?;
    protect(&service, &user, None)?;
    // "Update" keeps access before sign-in: the same record, with the new program.
    if let Some(record) = super::before::folder().map(|folder| folder.join(RECORD_FILE)).filter(|record| record.is_file()) {
        if allowed_user.as_deref() != Some(user.as_str()) {
            return super::before::withdraw();
        }
        drop(service);
        // Kept in memory: a copy in this folder would be readable for each user of the computer.
        let kept = std::fs::read(&record).map_err(|error| format!("the record was not kept: {error}"))?;
        return super::before::enroll(&kept, own.parent().ok_or("the folder of the app was not found")?);
    }
    Ok(())
}

fn system_folder() -> Option<PathBuf> {
    let mut name = [0u16; 260];
    let length = unsafe { GetSystemDirectoryW(Some(&mut name)) } as usize;
    (length > 0 && length < name.len()).then(|| PathBuf::from(text_of(&name)))
}

fn delete_later(program: &Path, folder: &Path) {
    let Some(system) = system_folder() else { return };
    let _ = Command::new(system.join("cmd.exe"))
        .raw_arg(format!("/d /c ping -n 3 127.0.0.1 >nul & del /f /q \"{}\" & rmdir \"{}\"", program.display(), folder.display()))
        .current_dir(&system)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn();
}

pub(crate) fn remove() -> Result<(), String> {
    let folder = installed_folder().ok_or("the Program Files folder was not found")?;
    if super::before::present() {
        super::before::withdraw()?;
    }
    let manager = manager()?;
    if let Some(service) = open(&manager)? {
        stop(&service)?;
        unsafe { DeleteService(service.0) }.map_err(failed("the service was not removed"))?;
    }
    if let Some(known) = allowed_now() {
        set_policy(policy_after_removal(policy(), known.earlier_policy))?;
    }
    let log = log_key();
    let _ = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(log.as_ptr())) };
    if !folder.exists() {
        return Ok(());
    }
    remove_leftovers(&folder);
    std::fs::remove_file(folder.join(ALLOWED_FILE)).or_else(|error| if error.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(error.to_string()) })?;
    let program = folder.join(SERVICE_PROGRAM);
    let own = own_program()?;
    if own.parent().is_some_and(|parent| parent.as_os_str().eq_ignore_ascii_case(folder.as_os_str())) {
        let old = folder.join(format!("removed-{}.exe", std::process::id()));
        std::fs::rename(&program, &old).map_err(|error| error.to_string())?;
        delete_later(&old, &folder);
        return Ok(());
    }
    let until = Instant::now() + STOP_PATIENCE;
    while program.exists() && std::fs::remove_file(&program).is_err() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(200));
    }
    std::fs::remove_dir(&folder).map_err(|error| error.to_string())
}
