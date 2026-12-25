//! The launcher entry of the Linux AppImage: port of `src/main/linux-desktop-entry.ts` (`installLinuxDesktopEntry`)
//! and of Electron's `setAsDefaultProtocolClient("codebot")` for it.
//!
//! An AppImage has no installer, so the app itself writes `$XDG_DATA_HOME/applications/codebot.desktop` (default
//! `~/.local/share/applications`): it starts this AppImage (`Exec="<AppImage>" %U`), shows the icon that the app
//! copies to `$XDG_DATA_HOME/icons/codebot.png`, owns the windows of the app (`StartupWMClass=codebot`) and takes the
//! `codebot://` links (`MimeType=x-scheme-handler/codebot;`). The scheme then goes to that entry (`xdg-settings set
//! default-url-scheme-handler codebot codebot.desktop`, as Chromium does; `xdg-mime default` when `xdg-settings`
//! fails).
//!
//! When another visible launcher with `StartupWMClass=codebot` starts the same AppImage (for example one from an
//! AppImage integration tool) and the GNOME dock does not pin `codebot.desktop`, the entry is hidden (`NoDisplay=true`,
//! no `StartupWMClass`), so the dock shows one icon. Each file is written only when its content changed (mode 0644).
//!
//! The windows get the WM class `codebot` as in Electron: the GTK program name is `codebot` ([`set_program_name`],
//! before GTK starts).
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DESKTOP_FILE_NAME: &str = "codebot.desktop";
pub const ICON_FILE_NAME: &str = "codebot.png";
pub const WM_CLASS: &str = "codebot";
const GSETTINGS_TIMEOUT: Duration = Duration::from_secs(2);
const SCHEME: &str = "codebot";

/// `linuxDesktopEntry`.
pub fn desktop_entry(app_image: &str, icon: &str, owns_window: bool) -> String {
    let mut lines = vec![
        "[Desktop Entry]".to_owned(),
        "Type=Application".to_owned(),
        "Name=CodeBot".to_owned(),
        "Comment=A local-first multi-agent desktop workspace.".to_owned(),
        format!("Exec={} %U", quote_executable(app_image)),
        format!("Icon={icon}"),
        "Terminal=false".to_owned(),
    ];
    if owns_window {
        lines.push("Categories=Development;".to_owned());
        lines.push(format!("StartupWMClass={WM_CLASS}"));
    } else {
        lines.push("NoDisplay=true".to_owned());
    }
    lines.push("MimeType=x-scheme-handler/codebot;".to_owned());
    format!("{}\n", lines.join("\n"))
}

/// `quoteExecutable`.
fn quote_executable(path: &str) -> String {
    let mut quoted = String::with_capacity(path.len() + 2);
    quoted.push('"');
    for character in path.chars() {
        if matches!(character, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

/// `desktopEntryKeys`: the keys of the `[Desktop Entry]` group (the first value of a key counts).
fn desktop_entry_keys(entry: &str) -> HashMap<String, String> {
    let mut keys = HashMap::new();
    let mut in_main_group = false;
    for line in entry.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)) {
        if line.starts_with('[') {
            in_main_group = line.trim() == "[Desktop Entry]";
        }
        if let Some(separator) = line.find('=').filter(|separator| *separator > 0)
            && in_main_group
        {
            let key = line[..separator].trim().to_owned();
            keys.entry(key).or_insert_with(|| line[separator + 1..].trim().to_owned());
        }
    }
    keys
}

/// `execProgram`: the program of an `Exec` value (quoted, with its escapes, or up to the first white space).
fn exec_program(exec: &str) -> String {
    if let Some(rest) = exec.strip_prefix('"') {
        let mut program = String::new();
        let mut characters = rest.chars();
        while let Some(character) = characters.next() {
            match character {
                '"' => return program,
                '\\' => match characters.next() {
                    Some(next) => program.push(next),
                    None => break,
                },
                other => program.push(other),
            }
        }
    }
    exec.split(char::is_whitespace).next().unwrap_or_default().to_owned()
}

/// `programsOfVisibleLauncherWithOurWindow`.
fn programs_of_visible_launcher_with_our_window(entry: &str) -> Vec<String> {
    let keys = desktop_entry_keys(entry);
    if keys.get("StartupWMClass").map(String::as_str) != Some(WM_CLASS) {
        return Vec::new();
    }
    if keys.get("NoDisplay").map(String::as_str) == Some("true") || keys.get("Hidden").map(String::as_str) == Some("true") {
        return Vec::new();
    }
    [keys.get("TryExec").cloned().unwrap_or_default(), exec_program(keys.get("Exec").map_or("", String::as_str))]
        .into_iter()
        .filter(|program| !program.is_empty())
        .collect()
}

fn resolved_path(path: &str) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
}

/// `otherLauncherStartsAppImage`.
fn other_launcher_starts_app_image(directory: &Path, app_image: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else { return false };
    let resolved = resolved_path(app_image);
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".desktop") || name == DESKTOP_FILE_NAME {
            return false;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else { return false };
        programs_of_visible_launcher_with_our_window(&text).iter().any(|program| program == app_image || resolved_path(program) == resolved)
    })
}

/// `runsGnomeShell`.
fn runs_gnome_shell(current_desktop: Option<&str>) -> bool {
    current_desktop.unwrap_or_default().split(':').any(|desktop| desktop.trim().eq_ignore_ascii_case("GNOME"))
}

/// The output of `gsettings get org.gnome.shell favorite-apps` leaves out our entry.
fn favorites_leave_out_our_launcher(output: &str) -> bool {
    output.trim().starts_with('[') && !output.contains(&format!("'{DESKTOP_FILE_NAME}'"))
}

/// The environment of the install (`DesktopEntryOptions`).
#[derive(Clone, Debug, Default)]
pub struct Environment {
    pub app_image: Option<String>,
    pub data_home: Option<String>,
    pub current_desktop: Option<String>,
    pub home: PathBuf,
}

impl Environment {
    pub fn of_process() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        Environment {
            app_image: std::env::var("APPIMAGE").ok(),
            data_home: std::env::var("XDG_DATA_HOME").ok(),
            current_desktop: std::env::var("XDG_CURRENT_DESKTOP").ok(),
            home,
        }
    }
}

/// `installLinuxDesktopEntry`: the path of the entry, or None (no AppImage, or the write failed). `favorites` reads the
/// GNOME dock's pinned apps (`gsettings`).
pub fn install(environment: &Environment, icon: &[u8], packaged_icon: &str, favorites: impl FnOnce() -> Option<String>) -> Option<PathBuf> {
    let app_image = environment.app_image.as_deref().map(str::trim).filter(|path| !path.is_empty())?;
    let data_home = environment.data_home.as_deref().map(str::trim).filter(|path| !path.is_empty());
    let data_directory = data_home.map_or_else(|| environment.home.join(".local").join("share"), PathBuf::from);
    let directory = data_directory.join("applications");
    let path = directory.join(DESKTOP_FILE_NAME);
    let icon_path = install_icon(&data_directory, icon, packaged_icon);
    let another_owns = other_launcher_starts_app_image(&directory, app_image)
        && runs_gnome_shell(environment.current_desktop.as_deref())
        && favorites().is_some_and(|output| favorites_leave_out_our_launcher(&output));
    let owns_window = !another_owns;
    let entry = desktop_entry(app_image, &icon_path, owns_window);
    if std::fs::read_to_string(&path).is_ok_and(|current| current == entry) {
        return Some(path);
    }
    match write_public(&directory, &path, entry.as_bytes()) {
        Ok(()) => {
            if owns_window {
                tracing::info!("Installed the desktop entry at {}.", path.display());
            } else {
                tracing::info!(
                    "Installed a hidden desktop entry at {}, because another launcher starts this AppImage and the dock does not pin this entry.",
                    path.display()
                );
            }
            Some(path)
        }
        Err(error) => {
            tracing::warn!("Unable to install the desktop entry, so codebot:// links stay unregistered. {error}");
            None
        }
    }
}

/// `installIcon`: the icon's path, or the packaged one when the copy failed.
fn install_icon(data_directory: &Path, icon: &[u8], packaged_icon: &str) -> String {
    let directory = data_directory.join("icons");
    let path = directory.join(ICON_FILE_NAME);
    if std::fs::read(&path).is_ok_and(|current| current == icon) {
        return path.to_string_lossy().into_owned();
    }
    match write_public(&directory, &path, icon) {
        Ok(()) => {
            tracing::info!("Installed the launcher icon at {}.", path.display());
            path.to_string_lossy().into_owned()
        }
        Err(error) => {
            tracing::warn!("Unable to install the launcher icon, so the entry names the packaged one. {error}");
            packaged_icon.to_owned()
        }
    }
}

/// Creates the folder and writes the file with mode 0644 (`writeFile(path, content, { mode: 0o644 })`).
fn write_public(directory: &Path, path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    std::fs::create_dir_all(directory)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o644);
    options.open(path)?.write_all(content)
}

/// Runs a program with a time limit; its standard output when it ended with success.
fn run_with_timeout(program: &str, arguments: &[&str], limit: Duration) -> Option<String> {
    use std::io::Read as _;
    // No console flag: Linux only.
    let mut child = std::process::Command::new(program)
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut output = String::new();
                child.stdout.take()?.read_to_string(&mut output).ok()?;
                return status.success().then_some(output);
            }
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Before GTK starts: the program name `codebot`, the WM class (X11) and app id (Wayland) of the windows, as in
/// Electron (`StartupWMClass=codebot`).
#[cfg(target_os = "linux")]
pub fn set_program_name() {
    gtk::glib::set_prgname(Some(WM_CLASS));
}

/// The start of a Linux app (`presentApplication`): in an AppImage, the entry and the scheme (off the main thread).
/// True for an AppImage: the scheme then goes to `codebot.desktop` and not to the deep-link plugin's own entry.
#[cfg(target_os = "linux")]
pub fn start() -> bool {
    let environment = Environment::of_process();
    if environment.app_image.as_deref().is_none_or(|path| path.trim().is_empty()) {
        return false;
    }
    std::thread::Builder::new()
        .name("codebot-desktop-entry".into())
        .spawn(move || {
            let favorites = || run_with_timeout("gsettings", &["get", "org.gnome.shell", "favorite-apps"], GSETTINGS_TIMEOUT);
            if install(&environment, APP_ICON, WM_CLASS, favorites).is_some() {
                register_scheme();
            }
        })
        .is_ok()
}

/// The app icon of the bundle (the PNG of the Tauri icons).
#[cfg(target_os = "linux")]
const APP_ICON: &[u8] = include_bytes!("../../icons/icon.png");

/// `setAsDefaultProtocolClient("codebot")` for `codebot.desktop`.
#[cfg(target_os = "linux")]
fn register_scheme() {
    let limit = Duration::from_secs(10);
    let settings = run_with_timeout("xdg-settings", &["set", "default-url-scheme-handler", SCHEME, DESKTOP_FILE_NAME], limit);
    if settings.is_none()
        && run_with_timeout("xdg-mime", &["default", DESKTOP_FILE_NAME, &format!("x-scheme-handler/{SCHEME}")], limit).is_none()
    {
        tracing::warn!("Unable to register the codebot:// scheme. Invitation links will not open CodeBot.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment(home: &Path, app_image: &str) -> Environment {
        Environment { app_image: Some(app_image.into()), data_home: None, current_desktop: Some("ubuntu:GNOME".into()), home: home.into() }
    }

    #[test]
    fn the_entry_is_that_of_electron() {
        assert_eq!(
            desktop_entry("/home/a/Apps/CodeBot \"x\" $y.AppImage", "/home/a/.local/share/icons/codebot.png", true),
            "[Desktop Entry]\nType=Application\nName=CodeBot\nComment=A local-first multi-agent desktop workspace.\nExec=\"/home/a/Apps/CodeBot \\\"x\\\" \\$y.AppImage\" %U\nIcon=/home/a/.local/share/icons/codebot.png\nTerminal=false\nCategories=Development;\nStartupWMClass=codebot\nMimeType=x-scheme-handler/codebot;\n"
        );
        assert_eq!(
            desktop_entry("/a.AppImage", "i", false),
            "[Desktop Entry]\nType=Application\nName=CodeBot\nComment=A local-first multi-agent desktop workspace.\nExec=\"/a.AppImage\" %U\nIcon=i\nTerminal=false\nNoDisplay=true\nMimeType=x-scheme-handler/codebot;\n"
        );
        let source = std::fs::read_to_string(format!("{}/../../src/main/linux-desktop-entry.ts", env!("CARGO_MANIFEST_DIR"))).unwrap();
        for line in [
            "\"Name=CodeBot\",",
            "\"Comment=A local-first multi-agent desktop workspace.\",",
            "\"MimeType=x-scheme-handler/codebot;\",",
            "...(ownsWindow ? [\"Categories=Development;\", `StartupWMClass=${WM_CLASS}`] : [\"NoDisplay=true\"]),",
            "const DESKTOP_FILE_NAME = \"codebot.desktop\";",
            "const ICON_FILE_NAME = \"codebot.png\";",
            "const WM_CLASS = \"codebot\";",
            "const GSETTINGS_TIMEOUT_MS = 2_000;",
            "`Installed a hidden desktop entry at ${path}, because another launcher starts this AppImage and the dock does not pin this entry.`",
            "\"Unable to install the launcher icon, so the entry names the packaged one.\",",
            "return `\"${path.replace(/([\"`$\\\\])/gu, \"\\\\$1\")}\"`;",
        ] {
            assert!(source.contains(line), "{line}");
        }
    }

    #[test]
    fn launcher_entries_are_read_as_in_electron() {
        assert_eq!(exec_program("\"/a b/c\\\"d\" %U"), "/a b/c\"d");
        assert_eq!(exec_program("/usr/bin/codebot --x"), "/usr/bin/codebot");
        assert_eq!(exec_program(""), "");
        let entry = "[Desktop Entry]\r\nStartupWMClass=codebot\r\nExec=/x.AppImage %U\r\nExec=/second\r\n[Desktop Action new]\r\nTryExec=/action\r\n";
        assert_eq!(programs_of_visible_launcher_with_our_window(entry), vec!["/x.AppImage".to_owned()]);
        assert_eq!(programs_of_visible_launcher_with_our_window("[Desktop Entry]\nStartupWMClass=codebot\nTryExec=/t\nExec=\"/e\" %U\n"), vec!["/t", "/e"]);
        assert!(programs_of_visible_launcher_with_our_window("[Desktop Entry]\nStartupWMClass=other\nExec=/x\n").is_empty());
        assert!(programs_of_visible_launcher_with_our_window("[Desktop Entry]\nStartupWMClass=codebot\nNoDisplay=true\nExec=/x\n").is_empty());
        assert!(programs_of_visible_launcher_with_our_window("[Desktop Entry]\nStartupWMClass=codebot\nHidden=true\nExec=/x\n").is_empty());
        assert!(runs_gnome_shell(Some("ubuntu:GNOME")));
        assert!(runs_gnome_shell(Some(" gnome ")));
        assert!(!runs_gnome_shell(Some("KDE")));
        assert!(!runs_gnome_shell(None));
        assert!(favorites_leave_out_our_launcher("['firefox.desktop', 'other.desktop']\n"));
        assert!(!favorites_leave_out_our_launcher("['codebot.desktop']"));
        assert!(!favorites_leave_out_our_launcher("No such schema"));
    }

    #[cfg_attr(windows, ignore = "the Linux desktop files have Linux paths")]
    #[test]
    fn the_install_writes_once_and_hides_behind_another_launcher() {
        let home = tempfile::tempdir().unwrap();
        let app_image = home.path().join("Apps").join("CodeBot.AppImage");
        std::fs::create_dir_all(app_image.parent().unwrap()).unwrap();
        std::fs::write(&app_image, b"elf").unwrap();
        let app_image = app_image.to_string_lossy().into_owned();
        let applications = home.path().join(".local/share/applications");
        let icon = home.path().join(".local/share/icons/codebot.png");
        // No AppImage: nothing.
        assert_eq!(install(&Environment { home: home.path().into(), ..Default::default() }, b"png", "/packaged.png", || None), None);
        assert!(!applications.exists());
        // The first start writes the icon and the entry with mode 0644.
        let path = install(&environment(home.path(), &app_image), b"png", "/packaged.png", || panic!("no other launcher")).unwrap();
        assert_eq!(path, applications.join(DESKTOP_FILE_NAME));
        assert_eq!(std::fs::read(&icon).unwrap(), b"png");
        let entry = std::fs::read_to_string(&path).unwrap();
        assert_eq!(entry, desktop_entry(&app_image, &icon.to_string_lossy(), true));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o644);
            assert_eq!(std::fs::metadata(&icon).unwrap().permissions().mode() & 0o777, 0o644);
        }
        // Another visible launcher of the same AppImage (through a link), not pinned by us: the entry hides.
        let link = home.path().join("link.AppImage");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&app_image, &link).unwrap();
        #[cfg(not(unix))]
        std::fs::copy(&app_image, &link).unwrap();
        let other = format!("[Desktop Entry]\nName=CodeBot\nExec=\"{}\" %U\nStartupWMClass=codebot\n", link.to_string_lossy());
        std::fs::write(applications.join("appimagekit-codebot.desktop"), other).unwrap();
        install(&environment(home.path(), &app_image), b"png", "/packaged.png", || Some("['firefox.desktop']".into())).unwrap();
        let hidden = std::fs::read_to_string(&path).unwrap();
        #[cfg(unix)]
        assert!(hidden.contains("NoDisplay=true") && !hidden.contains("StartupWMClass"), "{hidden}");
        // Pinned by the dock, or not GNOME: the entry owns the window again.
        install(&environment(home.path(), &app_image), b"png", "/packaged.png", || Some("['codebot.desktop']".into())).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("StartupWMClass=codebot"));
        let mut kde = environment(home.path(), &app_image);
        kde.current_desktop = Some("KDE".into());
        install(&kde, b"png", "/packaged.png", || panic!("gsettings is read only on GNOME")).unwrap();
        // XDG_DATA_HOME, and the packaged icon when the copy fails.
        let data_home = home.path().join("data");
        std::fs::create_dir_all(&data_home).unwrap();
        std::fs::write(data_home.join("icons"), b"a file, not a folder").unwrap();
        let mut custom = environment(home.path(), &app_image);
        custom.data_home = Some(format!(" {} ", data_home.to_string_lossy()));
        let path = install(&custom, b"png", "/packaged.png", || None).unwrap();
        assert_eq!(path, data_home.join("applications").join(DESKTOP_FILE_NAME));
        assert!(std::fs::read_to_string(&path).unwrap().contains("\nIcon=/packaged.png\n"));
        // A folder that cannot be written: no entry.
        let mut blocked = environment(home.path(), &app_image);
        let file = home.path().join("blocked");
        std::fs::write(&file, b"x").unwrap();
        blocked.data_home = Some(file.to_string_lossy().into_owned());
        assert_eq!(install(&blocked, b"png", "/packaged.png", || None), None);
    }

    #[test]
    fn a_slow_program_is_stopped() {
        #[cfg(unix)]
        {
            assert_eq!(run_with_timeout("sh", &["-c", "printf ok"], Duration::from_secs(5)).as_deref(), Some("ok"));
            assert_eq!(run_with_timeout("sh", &["-c", "exit 1"], Duration::from_secs(5)), None);
            let started = std::time::Instant::now();
            assert_eq!(run_with_timeout("sh", &["-c", "sleep 5"], Duration::from_millis(200)), None);
            assert!(started.elapsed() < Duration::from_secs(3));
        }
        assert_eq!(run_with_timeout("codebot-no-such-program", &[], Duration::from_secs(1)), None);
    }
}
