//! The switches of a Linux computer. Its screen, mouse, keys and clipboard are of no use to anybody at another computer
//! until "Allow remote desktop on this computer" is on: a new installation or an update shares nothing by itself.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const FILE: &str = "remote-screen-share";

pub struct Share {
    file: PathBuf,
    on: AtomicBool,
    /// This process is the one that the service started on the virtual desktop.
    own_desktop: bool,
    /// Access before sign-in is on.
    before: AtomicBool,
}

impl Share {
    /// `folder`: the data folder of the app.
    pub fn read(folder: &Path, own_desktop: bool) -> Self {
        let file = folder.join(FILE);
        let on = AtomicBool::new(file.is_file());
        Self { file, on, own_desktop, before: AtomicBool::new(own_desktop) }
    }

    pub fn on(&self) -> bool {
        self.on.load(Ordering::SeqCst)
    }

    pub fn before_sign_in(&self) -> bool {
        self.before.load(Ordering::SeqCst)
    }

    pub fn set_before_sign_in(&self, before: bool) {
        self.before.store(before, Ordering::SeqCst);
    }

    /// The screen may be shown and takes input now. On the virtual desktop, access before sign-in must be on too.
    pub fn allowed(&self) -> bool {
        self.on() && (!self.own_desktop || self.before_sign_in())
    }

    pub fn set(&self, on: bool) -> std::io::Result<()> {
        if !on {
            // First, so that sharing stops also when the file cannot be removed.
            self.on.store(false, Ordering::SeqCst);
            return match std::fs::remove_file(&self.file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        }
        if let Some(folder) = self.file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        std::fs::write(&self.file, "")?;
        self.on.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_shared_until_the_switch_is_on() {
        let folder = std::env::temp_dir().join(format!("codebot-share-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let share = Share::read(&folder, false);
        assert!(!share.on() && !share.allowed(), "off after an installation or an update");
        share.set(true).unwrap();
        assert!(share.allowed() && Share::read(&folder, false).allowed());
        let own = Share::read(&folder, true);
        assert!(own.allowed());
        own.set_before_sign_in(false);
        assert!(!own.allowed(), "the virtual desktop is for access before sign-in only");
        share.set(false).unwrap();
        share.set(false).unwrap();
        assert!(!share.allowed() && !Share::read(&folder, false).allowed());
        let _ = std::fs::remove_dir_all(&folder);
    }
}
