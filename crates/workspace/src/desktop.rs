//! Desktop shell actions (the Electron `shell` calls in explorer-desktop.ts).
use std::path::Path;

pub trait Desktop: Send + Sync {
    fn trash(&self, path: &Path) -> Result<(), String>;
    fn reveal(&self, path: &Path) -> Result<(), String>;
}

/// Uses the OS trash and the platform file manager.
pub struct SystemDesktop;

impl Desktop for SystemDesktop {
    fn trash(&self, path: &Path) -> Result<(), String> {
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
            command.arg(format!("/select,{}", path.display()));
        } else {
            command = Command::new("xdg-open");
            command.arg(path.parent().unwrap_or(path));
        }
        command.spawn().map(|_| ()).map_err(|error| error.to_string())
    }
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
