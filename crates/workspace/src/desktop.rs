//! Desktop shell actions (the Electron `shell` calls in explorer-desktop.ts).
use std::path::Path;

pub trait Desktop: Send + Sync {
    fn trash(&self, path: &Path) -> Result<(), String>;
    fn reveal(&self, path: &Path) -> Result<(), String>;
}

/// The folder that takes the place of the trash in a test of the app (`codebot_os::test_mode`).
pub const TEST_TRASH_ENV: &str = "CODEBOT_SHELL_TEST_TRASH_DIR";

fn test_trash() -> Option<std::ffi::OsString> {
    if !codebot_os::test_mode::BUILT_IN {
        return None;
    }
    std::env::var_os(TEST_TRASH_ENV).filter(|folder| !folder.is_empty())
}

/// Uses the OS trash and the platform file manager.
pub struct SystemDesktop;

impl Desktop for SystemDesktop {
    fn trash(&self, path: &Path) -> Result<(), String> {
        if let Some(folder) = test_trash() {
            let (folder, name) = (Path::new(&folder), path.file_name().unwrap_or_default().to_string_lossy());
            let place = folder.join(format!("{} {name}", std::fs::read_dir(folder).map_or(0, Iterator::count)));
            return std::fs::rename(path, place).map_err(|error| error.to_string());
        }
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut context = trash::TrashContext::new();
        #[cfg(target_os = "macos")]
        {
            use trash::macos::{DeleteMethod, TrashContextExtMacos};
            context.set_delete_method(DeleteMethod::NsFileManager);
        }
        context.delete(path).map_err(|error| error.to_string())
    }

    fn reveal(&self, path: &Path) -> Result<(), String> {
        use std::process::Command;
        let mut command;
        if cfg!(target_os = "macos") {
            command = Command::new("open");
            command.arg("-R").arg(path);
        } else if cfg!(windows) {
            command = Command::new("explorer");
            // As it is: the quotes of `arg` around the whole text make Explorer open the Documents folder instead.
            #[cfg(windows)]
            std::os::windows::process::CommandExt::raw_arg(&mut command, explorer_select(&path.to_string_lossy()));
        } else {
            command = Command::new("xdg-open");
            command.arg(path.parent().unwrap_or(path));
            codebot_bridge::app_image::leave_out(&mut command);
        }
        command.spawn().map(|_| ()).map_err(|error| error.to_string())
    }
}

/// The argument of Explorer that selects `path`: the quotes go around the path only, and Explorer knows only `\`.
#[cfg_attr(not(windows), allow(dead_code))]
fn explorer_select(path: &str) -> String {
    format!("/select,\"{}\"", path.replace('/', "\\"))
}

/// For tests: records calls, touches nothing.
#[derive(Default)]
pub struct RecordingDesktop {
    pub trashed: std::sync::Mutex<Vec<std::path::PathBuf>>,
    pub revealed: std::sync::Mutex<Vec<std::path::PathBuf>>,
}

impl Desktop for RecordingDesktop {
    fn trash(&self, path: &Path) -> Result<(), String> {
        self.trashed.lock().unwrap().push(path.to_path_buf());
        std::fs::remove_file(path).or_else(|_| std::fs::remove_dir_all(path)).map_err(|e| e.to_string())
    }
    fn reveal(&self, path: &Path) -> Result<(), String> {
        self.revealed.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn explorer_gets_quotes_around_the_path_only() {
        assert_eq!(super::explorer_select(r"C:\Users\Pat Smith\a, b.txt"), r#"/select,"C:\Users\Pat Smith\a, b.txt""#);
        assert_eq!(super::explorer_select("C:\\work/notes.md"), r#"/select,"C:\work\notes.md""#);
    }
}
