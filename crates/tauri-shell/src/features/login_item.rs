//! Launch at login: port of `src/main/login-item.ts`.
//!
//! - macOS: `SMAppService.mainAppService` (what Electron's `app.setLoginItemSettings` uses on macOS 13 and later). On
//!   since `status == enabled`; a login item that the user turned off in System Settings counts as off.
//! - Windows: the `Run` value of the current user, named by the AppUserModelId `app.codebot.desktop` (Electron's default
//!   name), with the quoted executable path; off removes it and its `StartupApproved` value. Read as Electron's
//!   `executableWillLaunchAtLogin`: a `Run` value of the current user or the machine that starts this executable and
//!   that Task Manager has not turned off (`StartupApproved`, odd first byte).
//! - Linux: the autostart file `$XDG_CONFIG_HOME/autostart/codebot.desktop` (`codebot-<variant>.desktop` for other
//!   variants), `Exec` is the AppImage or the executable; `refresh` writes it again after an update moved the program.
//!
//! As in Electron, only a packaged app has a login item: development runs answer `launchAtLogin: null`.
use std::path::{Path, PathBuf};

/// The product name of the autostart entry (`app.name`, `app.setName("OpenBot Code")`).
pub const APP_NAME: &str = "OpenBot Code";
/// The Windows AppUserModelId of the packaged app (`WINDOWS_APP_USER_MODEL_ID`), the name of its `Run` value.
#[cfg_attr(not(windows), allow(dead_code))]
pub const WINDOWS_APP_USER_MODEL_ID: &str = "app.codebot.desktop";

pub trait LoginItem: Send + Sync {
    fn read(&self) -> Result<bool, String>;
    fn write(&self, enabled: bool) -> Result<(), String>;
    fn refresh(&self) -> Result<(), String>;
}

/// `createLoginItem`: `None` for a development run (`!app.isPackaged`).
pub fn create(packaged: bool, app_variant: &str) -> Option<Box<dyn LoginItem>> {
    if !packaged {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let config_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let executable = std::env::var_os("APPIMAGE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .unwrap_or_default();
        Some(Box::new(LinuxAutostart::new(config_home.as_deref(), &home, app_variant, executable)))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = app_variant;
        Some(Box::new(macos::MainAppService))
    }
    #[cfg(windows)]
    {
        let _ = app_variant;
        let executable = std::env::current_exe().map_err(|error| error.to_string()).ok()?;
        Some(Box::new(windows_run::RunValue { name: WINDOWS_APP_USER_MODEL_ID.into(), executable }))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = app_variant;
        None
    }
}

/// The autostart file of a Linux desktop (freedesktop autostart specification).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct LinuxAutostart {
    path: PathBuf,
    executable: PathBuf,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl LinuxAutostart {
    /// `configHome && isAbsolute(configHome) ? configHome : join(homedir(), ".config")`.
    pub fn new(config_home: Option<&Path>, home: &Path, app_variant: &str, executable: PathBuf) -> Self {
        let config = config_home.filter(|path| path.is_absolute()).map_or_else(|| home.join(".config"), Path::to_path_buf);
        let file = if app_variant == "production" { "codebot.desktop".to_owned() } else { format!("codebot-{app_variant}.desktop") };
        Self { path: config.join("autostart").join(file), executable }
    }

    #[cfg(test)]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn create(&self) -> Result<(), String> {
        let entry = autostart_entry(&self.executable.to_string_lossy())?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        crate::prefs::write_atomically(&self.path, entry.as_bytes()).map_err(|error| error.to_string())
    }
}

impl LoginItem for LinuxAutostart {
    fn read(&self) -> Result<bool, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(contents) => Ok(enabled_autostart_entry(&contents)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.to_string()),
        }
    }

    fn write(&self, enabled: bool) -> Result<(), String> {
        if enabled {
            return self.create();
        }
        match std::fs::remove_file(&self.path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
            _ => Ok(()),
        }
    }

    fn refresh(&self) -> Result<(), String> {
        if self.read()? { self.create() } else { Ok(()) }
    }
}

/// `isEnabledAutostartEntry`: on unless the `[Desktop Entry]` group says `Hidden=true` or
/// `X-GNOME-Autostart-enabled=false`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn enabled_autostart_entry(contents: &str) -> bool {
    let mut group = "";
    for line in contents.split('\n') {
        let trimmed = line.strip_suffix('\r').unwrap_or(line).trim();
        if trimmed.starts_with('[') {
            group = trimmed;
        } else if group == "[Desktop Entry]" {
            let mut parts = trimmed.split('=').map(str::trim);
            let (key, value) = (parts.next().unwrap_or(""), parts.next());
            if (key == "Hidden" && value == Some("true")) || (key == "X-GNOME-Autostart-enabled" && value == Some("false")) {
                return false;
            }
        }
    }
    true
}

/// `autostartEntry`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn autostart_entry(executable: &str) -> Result<String, String> {
    Ok(["[Desktop Entry]", "Type=Application", &format!("Name={APP_NAME}"), &format!("Exec={}", desktop_entry_exec(executable)?), "Terminal=false", "X-GNOME-Autostart-enabled=true", ""]
        .join("\n"))
}

/// `desktopEntryExec`: the path in double quotes (`"`, `` ` ``, `$` and `\` escaped), then `\` and `%` escaped again for
/// the desktop entry string.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn desktop_entry_exec(executable: &str) -> Result<String, String> {
    if executable.contains(['\n', '\r']) {
        return Err("The executable path contains a line break.".into());
    }
    let mut quoted = String::from("\"");
    for character in executable.chars() {
        if matches!(character, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    Ok(quoted.replace('\\', "\\\\").replace('%', "%%"))
}

/// `FormatCommandLineString` of Electron on Windows: the executable in double quotes (no arguments).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_run_command(executable: &Path) -> String {
    format!("\"{}\"", executable.display())
}

/// Task Manager's `StartupApproved` data: an odd first byte is "turned off".
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_startup_approved(data: Option<&[u8]>) -> bool {
    data.and_then(|bytes| bytes.first()).is_none_or(|first| first & 1 == 0)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::msg_send;

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {}

    /// `SMAppServiceStatusEnabled`.
    const STATUS_ENABLED: isize = 1;

    pub struct MainAppService;

    fn main_app_service() -> Result<Retained<AnyObject>, String> {
        let class = AnyClass::get(c"SMAppService").ok_or("Launch at login needs macOS 13 or later.")?;
        let service: Option<Retained<AnyObject>> = unsafe { msg_send![class, mainAppService] };
        service.ok_or_else(|| "The login item service is not available.".into())
    }

    fn call(selector: &str, enable: bool) -> Result<(), String> {
        let service = main_app_service()?;
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let done: Bool = if enable {
            unsafe { msg_send![&*service, registerAndReturnError: &mut error] }
        } else {
            unsafe { msg_send![&*service, unregisterAndReturnError: &mut error] }
        };
        if done.as_bool() {
            return Ok(());
        }
        let text = if error.is_null() {
            format!("{selector} failed")
        } else {
            let description: Option<Retained<objc2_foundation::NSString>> = unsafe { msg_send![error, localizedDescription] };
            description.map_or_else(|| format!("{selector} failed"), |text| text.to_string())
        };
        Err(text)
    }

    impl super::LoginItem for MainAppService {
        fn read(&self) -> Result<bool, String> {
            let service = main_app_service()?;
            let status: isize = unsafe { msg_send![&*service, status] };
            Ok(status == STATUS_ENABLED)
        }

        fn write(&self, enabled: bool) -> Result<(), String> {
            if enabled == self.read()? {
                return Ok(());
            }
            call(if enabled { "register" } else { "unregister" }, enabled)
        }

        fn refresh(&self) -> Result<(), String> {
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_service_class_answers_its_status() {
            let service = super::main_app_service().expect("macOS 13 or later");
            let status: isize = unsafe { objc2::msg_send![&*service, status] };
            assert!((0..=3).contains(&status), "{status}");
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_run {
    use std::path::PathBuf;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
        REG_SAM_FLAGS, REG_SZ, RRF_RT_REG_BINARY, RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegEnumValueW,
        RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::{HSTRING, PCWSTR};

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

    pub struct RunValue {
        pub name: String,
        pub executable: PathBuf,
    }

    fn check(code: WIN32_ERROR) -> Result<(), String> {
        if code == ERROR_SUCCESS { Ok(()) } else { Err(windows::core::Error::from(code.to_hresult()).message()) }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open(root: HKEY, path: &str, access: REG_SAM_FLAGS) -> Option<HKEY> {
        let mut key = HKEY::default();
        let path = HSTRING::from(path);
        (unsafe { RegOpenKeyExW(root, &path, None, access, &mut key) } == ERROR_SUCCESS).then_some(key)
    }

    fn values(root: HKEY) -> Vec<(String, String)> {
        let Some(key) = open(root, RUN, KEY_READ) else { return Vec::new() };
        let mut found = Vec::new();
        for index in 0.. {
            let mut name = vec![0u16; 16_384];
            let mut name_length = name.len() as u32;
            let mut data = vec![0u8; 65_536];
            let mut data_length = data.len() as u32;
            let mut kind = 0u32;
            let code = unsafe {
                RegEnumValueW(
                    key,
                    index,
                    Some(windows::core::PWSTR(name.as_mut_ptr())),
                    &mut name_length,
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut data_length),
                )
            };
            if code != ERROR_SUCCESS {
                break;
            }
            if kind != REG_SZ.0 && kind != REG_EXPAND_SZ.0 {
                continue;
            }
            let units: Vec<u16> = data[..data_length as usize].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
            let text = String::from_utf16_lossy(&units).trim_end_matches('\0').to_owned();
            found.push((String::from_utf16_lossy(&name[..name_length as usize]), text));
        }
        unsafe {
            let _ = RegCloseKey(key);
        }
        found
    }

    fn approved_data(root: HKEY, name: &str) -> Option<Vec<u8>> {
        let mut data = vec![0u8; 64];
        let mut length = data.len() as u32;
        let code = unsafe {
            RegGetValueW(
                root,
                &HSTRING::from(APPROVED),
                &HSTRING::from(name),
                RRF_RT_REG_BINARY,
                None,
                Some(data.as_mut_ptr().cast()),
                Some(&mut length),
            )
        };
        (code == ERROR_SUCCESS).then(|| data[..length as usize].to_vec())
    }

    fn delete(root: HKEY, path: &str, name: &str) -> Result<(), String> {
        let code = unsafe { RegDeleteKeyValueW(root, &HSTRING::from(path), &HSTRING::from(name)) };
        if code == ERROR_FILE_NOT_FOUND { Ok(()) } else { check(code) }
    }

    impl super::LoginItem for RunValue {
        fn read(&self) -> Result<bool, String> {
            let command = super::windows_run_command(&self.executable).to_lowercase();
            Ok([HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().any(|root| {
                values(root).into_iter().any(|(name, data)| {
                    data.to_lowercase() == command && super::windows_startup_approved(approved_data(root, &name).as_deref())
                })
            }))
        }

        fn write(&self, enabled: bool) -> Result<(), String> {
            if !enabled {
                delete(HKEY_CURRENT_USER, APPROVED, &self.name)?;
                return delete(HKEY_CURRENT_USER, RUN, &self.name);
            }
            let mut key = HKEY::default();
            check(unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(RUN),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut key,
                    None,
                )
            })?;
            let data = wide(&super::windows_run_command(&self.executable));
            let bytes: Vec<u8> = data.iter().flat_map(|unit| unit.to_le_bytes()).collect();
            let written = check(unsafe { RegSetValueExW(key, &HSTRING::from(self.name.as_str()), None, REG_SZ, Some(&bytes)) });
            unsafe {
                let _ = RegCloseKey(key);
            }
            written?;
            delete(HKEY_CURRENT_USER, APPROVED, &self.name)
        }

        fn refresh(&self) -> Result<(), String> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg_attr(windows, ignore = "the Linux desktop files have Linux paths")]
    #[test]
    fn the_linux_autostart_file_matches_electron() {
        let home = Path::new("/home/ada");
        let item = LinuxAutostart::new(Some(Path::new("relative/config")), home, "production", "/opt/OpenBot Code/codebot".into());
        assert_eq!(item.path(), Path::new("/home/ada/.config/autostart/codebot.desktop"));
        let preview = LinuxAutostart::new(Some(Path::new("/xdg")), home, "preview", PathBuf::new());
        assert_eq!(preview.path(), Path::new("/xdg/autostart/codebot-preview.desktop"));
        assert_eq!(
            autostart_entry("/opt/OpenBot Code/codebot").unwrap(),
            "[Desktop Entry]\nType=Application\nName=OpenBot Code\nExec=\"/opt/OpenBot Code/codebot\"\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
        );
        assert_eq!(desktop_entry_exec(r#"/a "b"/$c`d\e%f"#).unwrap(), r#""/a \\"b\\"/\\$c\\`d\\\\e%%f""#);
        assert!(desktop_entry_exec("/a\nb").is_err());
    }

    #[test]
    fn autostart_entries_can_be_turned_off_in_the_file() {
        assert!(enabled_autostart_entry("[Desktop Entry]\nType=Application\n"));
        assert!(!enabled_autostart_entry("[Desktop Entry]\r\nHidden = true\r\n"));
        assert!(!enabled_autostart_entry("[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n"));
        assert!(enabled_autostart_entry("[Other]\nHidden=true\n[Desktop Entry]\nName=x\n"));
        assert!(enabled_autostart_entry("[Desktop Entry]\nHidden=false\n"));
        assert!(!enabled_autostart_entry("[Desktop Entry]\nHidden=true=yes\n"), "JavaScript's split(\"=\", 2) drops the rest");
    }

    #[test]
    fn the_autostart_file_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let item = LinuxAutostart::new(Some(dir.path()), dir.path(), "production", "/usr/bin/codebot".into());
        assert_eq!(item.read(), Ok(false));
        item.write(true).unwrap();
        assert_eq!(item.read(), Ok(true));
        let written = std::fs::read_to_string(item.path()).unwrap();
        assert!(written.contains("Exec=\"/usr/bin/codebot\""));
        let moved = LinuxAutostart::new(Some(dir.path()), dir.path(), "production", "/opt/new/codebot".into());
        moved.refresh().unwrap();
        assert!(std::fs::read_to_string(item.path()).unwrap().contains("Exec=\"/opt/new/codebot\""), "refresh follows the program");
        item.write(false).unwrap();
        assert_eq!(item.read(), Ok(false));
        item.write(false).unwrap();
        moved.refresh().unwrap();
        assert!(!item.path().exists(), "refresh does not turn it on");
    }

    #[test]
    fn windows_values() {
        assert_eq!(windows_run_command(Path::new(r"C:\Program Files\OpenBot Code\OpenBot Code.exe")), "\"C:\\Program Files\\OpenBot Code\\OpenBot Code.exe\"");
        assert!(windows_startup_approved(None));
        assert!(windows_startup_approved(Some(&[2, 0, 0])));
        assert!(windows_startup_approved(Some(&[6])));
        assert!(!windows_startup_approved(Some(&[3, 0])));
        assert!(windows_startup_approved(Some(&[])));
    }

    #[test]
    fn development_runs_have_no_login_item() {
        assert!(create(false, "dev").is_none());
    }

    #[test]
    fn the_names_are_the_electron_ones() {
        let read = |file: &str| std::fs::read_to_string(format!("{}/../../src/main/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert!(read("index.ts").contains(&format!("app.setName(\"{APP_NAME}\");")));
        assert!(read("index.ts").contains(&format!("app.isPackaged ? \"{WINDOWS_APP_USER_MODEL_ID}\" : ")));
        let login = read("login-item.ts");
        assert!(login.contains("\"codebot.desktop\" : `codebot-${options.appVariant}.desktop`"));
        assert!(login.contains("\"X-GNOME-Autostart-enabled=true\""));
    }
}
