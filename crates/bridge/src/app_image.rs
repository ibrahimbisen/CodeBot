use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

const OF_THE_START_PROGRAM: [&str; 6] =
    ["APPIMAGE", "ARGV0", "GST_REGISTRY_REUSE_PLUGIN_SCANNER", "GTK_THEME", "OWD", "PYTHONDONTWRITEBYTECODE"];
const NOT_FOR_THE_APP: [&str; 8] = [
    "GI_TYPELIB_PATH",
    "LD_LIBRARY_PATH",
    "PATH",
    "PERLLIB",
    "PYTHONDONTWRITEBYTECODE",
    "PYTHONHOME",
    "PYTHONPATH",
    "QT_PLUGIN_PATH",
];
const DATA_FOLDER_OF_THE_START_PROGRAM: &str = "/usr/share";
const MOUNTED_APP_IMAGE: &str = ".mount_";
const WEB_PROGRAM: &str = "usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/WebKitWebProcess.program";

pub type Change = (String, Option<String>);

struct AppImage {
    folder: PathBuf,
    real_folder: PathBuf,
}

impl AppImage {
    fn of_this_program() -> Option<Self> {
        let folder = PathBuf::from(std::env::var_os("APPDIR").filter(|folder| !folder.is_empty())?);
        let real_folder = folder.canonicalize().ok()?;
        let inside = std::env::current_exe().ok()?.starts_with(&real_folder);
        inside.then_some(Self { folder, real_folder })
    }

    fn has(&self, entry: &str) -> bool {
        let entry = Path::new(entry);
        entry.starts_with(&self.folder) || entry.starts_with(&self.real_folder) || in_a_mounted_app_image(entry)
    }

    fn value_without(&self, name: &str, value: &str) -> Option<String> {
        if OF_THE_START_PROGRAM.contains(&name) {
            return None;
        }
        if !value.split(':').any(|entry| self.has(entry)) {
            return Some(value.to_owned());
        }
        let mut follows_own = false;
        let mut left = Vec::new();
        for entry in value.split(':') {
            let own = self.has(entry);
            let added = follows_own && name == "XDG_DATA_DIRS" && entry == DATA_FOLDER_OF_THE_START_PROGRAM;
            if !own && !added && !entry.is_empty() {
                left.push(entry);
            }
            follows_own = own;
        }
        (!left.is_empty()).then(|| left.join(":"))
    }

    fn changes(&self) -> Vec<Change> {
        std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .filter_map(|(name, value)| {
                let left = self.value_without(&name, &value);
                (left.as_ref() != Some(&value)).then_some((name, left))
            })
            .collect()
    }
}

fn in_a_mounted_app_image(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str().to_string_lossy().starts_with(MOUNTED_APP_IMAGE))
}

pub fn changes_for_the_app() -> Vec<Change> {
    let Some(image) = AppImage::of_this_program() else { return Vec::new() };
    let web_programs_find_libraries = image.folder.join(WEB_PROGRAM).is_file();
    let mut changes = image.changes();
    changes.retain(|(name, _)| {
        NOT_FOR_THE_APP.contains(&name.as_str()) && (web_programs_find_libraries || name != "LD_LIBRARY_PATH")
    });
    changes
}

pub fn changes_for_programs() -> Vec<Change> {
    AppImage::of_this_program().map(|image| image.changes()).unwrap_or_default()
}

pub fn leave_out(command: &mut Command) -> &mut Command {
    for (name, left) in changes_for_programs() {
        let given = command.get_envs().find(|(key, _)| *key == OsStr::new(&name)).map(|(_, value)| value.map(OsStr::to_owned));
        if given.is_some_and(|given| given != std::env::var_os(&name)) {
            continue;
        }
        match left {
            Some(left) => command.env(name, left),
            None => command.env_remove(name),
        };
    }
    command
}
