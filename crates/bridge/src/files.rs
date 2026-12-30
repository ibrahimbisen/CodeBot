use std::io::{Error, ErrorKind};

const SHARING_VIOLATION: i32 = 32;
const LOCK_VIOLATION: i32 = 33;
const PRIVILEGE_NOT_HELD: i32 = 1314;

pub fn held_by_another_program(error: &Error) -> bool {
    cfg!(windows) && held(error)
}

fn held(error: &Error) -> bool {
    matches!(error.kind(), ErrorKind::PermissionDenied | ErrorKind::ResourceBusy)
        || matches!(error.raw_os_error(), Some(SHARING_VIOLATION | LOCK_VIOLATION))
}

pub fn windows_errno(number: i32) -> Option<(&'static str, &'static str)> {
    match number {
        SHARING_VIOLATION | LOCK_VIOLATION => Some(("EBUSY", "resource busy or locked")),
        PRIVILEGE_NOT_HELD => Some(("EPERM", "operation not permitted")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_another_program_uses_is_held() {
        for number in [32, 33] {
            assert!(held(&Error::from_raw_os_error(number)));
            assert_eq!(windows_errno(number).map(|(name, _)| name), Some("EBUSY"));
        }
        assert!(held(&Error::from(ErrorKind::PermissionDenied)));
        assert!(!held(&Error::from(ErrorKind::NotFound)));
        assert_eq!(windows_errno(1314).map(|(name, _)| name), Some("EPERM"));
        assert_eq!(windows_errno(2), None);
        assert_eq!(held_by_another_program(&Error::from_raw_os_error(32)), cfg!(windows));
    }

    #[cfg(windows)]
    #[test]
    fn windows_gives_the_number_and_no_kind() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("codebot-held-{}.json", std::process::id()));
        std::fs::write(&path, "1").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        let error = std::fs::read(&path).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(SHARING_VIOLATION));
        assert!(held_by_another_program(&error));
        drop(held);
        std::fs::remove_file(&path).unwrap();
    }
}
