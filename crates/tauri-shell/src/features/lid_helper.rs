#![allow(unsafe_code)]
use std::ffi::{CStr, c_char, c_void};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use block2::{Block, RcBlock};
use objc2_foundation::NSString;

pub const LABEL: &str = "app.codebot.desktop.lid";
const LABEL_C: &CStr = c"app.codebot.desktop.lid";
const INSTALLED: &str = "/Library/PrivilegedHelperTools/app.codebot.desktop.lid";
const ANSWER_WAIT: Duration = Duration::from_secs(4);
const START_TRIES: u32 = 5;
const PROMPT: &str = "CodeBot wants to keep working with the lid closed. This works only while the Mac charges. The Mac stays warm: do not put it in a bag.";

pub const REFUSED: &str = "The switch stays off: macOS did not get your approval.";
const NOT_STARTED: &str = "The switch stays off: the sleep helper did not start. Look at CodeBot in System Settings > General > Login Items.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Request {
    Allow = 1,
    Prevent = 2,
    Remove = 3,
}

type Xpc = *mut c_void;

unsafe extern "C" {
    static _xpc_type_dictionary: c_void;
    fn xpc_connection_create_mach_service(name: *const c_char, queue: *mut c_void, flags: u64) -> Xpc;
    fn xpc_connection_set_event_handler(connection: Xpc, handler: &Block<dyn Fn(Xpc)>);
    fn xpc_connection_resume(connection: Xpc);
    fn xpc_connection_cancel(connection: Xpc);
    fn xpc_connection_send_message_with_reply(connection: Xpc, message: Xpc, queue: *mut c_void, handler: &Block<dyn Fn(Xpc)>);
    fn xpc_dictionary_create(keys: *const *const c_char, values: *const Xpc, count: usize) -> Xpc;
    fn xpc_dictionary_set_uint64(dictionary: Xpc, key: *const c_char, value: u64);
    fn xpc_dictionary_get_bool(dictionary: Xpc, key: *const c_char) -> bool;
    fn xpc_get_type(object: Xpc) -> *const c_void;
    fn xpc_release(object: Xpc);
}

const MACH_SERVICE_PRIVILEGED: u64 = 1 << 1;

pub fn send(request: Request) -> bool {
    let (answer, answered) = mpsc::channel();
    let ignore: RcBlock<dyn Fn(Xpc)> = RcBlock::new(|_: Xpc| {});
    let reply: RcBlock<dyn Fn(Xpc)> = RcBlock::new(move |event: Xpc| {
        let done = unsafe {
            std::ptr::eq(xpc_get_type(event), &raw const _xpc_type_dictionary) && xpc_dictionary_get_bool(event, c"done".as_ptr())
        };
        let _ = answer.send(done);
    });
    unsafe {
        let connection = xpc_connection_create_mach_service(LABEL_C.as_ptr(), std::ptr::null_mut(), MACH_SERVICE_PRIVILEGED);
        xpc_connection_set_event_handler(connection, &ignore);
        xpc_connection_resume(connection);
        let message = xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0);
        xpc_dictionary_set_uint64(message, c"request".as_ptr(), request as u64);
        xpc_connection_send_message_with_reply(connection, message, std::ptr::null_mut(), &reply);
        xpc_release(message);
        let done = answered.recv_timeout(ANSWER_WAIT).unwrap_or(false);
        xpc_connection_cancel(connection);
        xpc_release(connection);
        done
    }
}

pub fn bundled() -> bool {
    let helper = || -> Option<PathBuf> {
        let program = std::env::current_exe().ok()?.canonicalize().ok()?;
        Some(program.parent()?.parent()?.join("Library/LaunchServices").join(LABEL))
    };
    helper().is_some_and(|path| path.is_file())
}

pub fn installed() -> bool {
    std::path::Path::new(INSTALLED).is_file()
}

pub fn install() -> Result<(), String> {
    if installed() && send(Request::Allow) {
        return Ok(());
    }
    bless()?;
    for _ in 0..START_TRIES {
        if send(Request::Allow) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(NOT_STARTED.to_owned())
}

#[repr(C)]
struct AuthorizationItem {
    name: *const c_char,
    length: usize,
    value: *mut c_void,
    flags: u32,
}

#[repr(C)]
struct AuthorizationItemSet {
    count: u32,
    items: *mut AuthorizationItem,
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn AuthorizationCreate(rights: *const AuthorizationItemSet, environment: *const AuthorizationItemSet, flags: u32, out: *mut *mut c_void) -> i32;
    fn AuthorizationCopyRights(
        authorization: *mut c_void,
        rights: *const AuthorizationItemSet,
        environment: *const AuthorizationItemSet,
        flags: u32,
        granted: *mut *mut c_void,
    ) -> i32;
    fn AuthorizationFree(authorization: *mut c_void, flags: u32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFErrorGetCode(error: *const c_void) -> isize;
    fn CFRelease(value: *const c_void);
}

const INTERACTION_ALLOWED: u32 = 1;
const EXTEND_RIGHTS: u32 = 1 << 1;
const DESTROY_RIGHTS: u32 = 1 << 3;
const PRE_AUTHORIZE: u32 = 1 << 4;

type Bless = unsafe extern "C" fn(*const c_void, *const c_void, *mut c_void, *mut *const c_void) -> u8;

fn service_management() -> Option<(Bless, *const c_void)> {
    unsafe {
        let library = libc::dlopen(
            c"/System/Library/Frameworks/ServiceManagement.framework/ServiceManagement".as_ptr(),
            libc::RTLD_LAZY,
        );
        if library.is_null() {
            return None;
        }
        let bless = libc::dlsym(library, c"SMJobBless".as_ptr());
        let domain = libc::dlsym(library, c"kSMDomainSystemLaunchd".as_ptr()).cast::<*const c_void>();
        if bless.is_null() || domain.is_null() {
            return None;
        }
        Some((std::mem::transmute::<*mut c_void, Bless>(bless), *domain))
    }
}

fn bless() -> Result<(), String> {
    let (bless, domain) = service_management().ok_or("This version of macOS cannot install the sleep helper.")?;
    let mut right = AuthorizationItem {
        name: c"com.apple.ServiceManagement.blesshelper".as_ptr(),
        length: 0,
        value: std::ptr::null_mut(),
        flags: 0,
    };
    let rights = AuthorizationItemSet { count: 1, items: &mut right };
    let mut prompt = AuthorizationItem {
        name: c"prompt".as_ptr(),
        length: PROMPT.len(),
        value: PROMPT.as_ptr().cast_mut().cast(),
        flags: 0,
    };
    let environment = AuthorizationItemSet { count: 1, items: &mut prompt };
    let label = NSString::from_str(LABEL);
    unsafe {
        let mut authorization = std::ptr::null_mut();
        if AuthorizationCreate(std::ptr::null(), std::ptr::null(), 0, &mut authorization) != 0 {
            return Err(REFUSED.to_owned());
        }
        let flags = INTERACTION_ALLOWED | EXTEND_RIGHTS | PRE_AUTHORIZE;
        let status = AuthorizationCopyRights(authorization, &rights, &environment, flags, std::ptr::null_mut());
        let mut result = Err(REFUSED.to_owned());
        if status == 0 {
            let mut error = std::ptr::null();
            result = if bless(domain, (&*label as *const NSString).cast(), authorization, &mut error) != 0 {
                Ok(())
            } else {
                let code = if error.is_null() { 0 } else { CFErrorGetCode(error) };
                Err(format!("The switch stays off: macOS did not install the sleep helper (error {code})."))
            };
            if !error.is_null() {
                CFRelease(error);
            }
        }
        AuthorizationFree(authorization, DESTROY_RIGHTS);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELPER: &str = include_str!("../../lid-helper/main.c");
    const HELPER_INFO: &str = include_str!("../../lid-helper/Info.plist");
    const HELPER_JOB: &str = include_str!("../../lid-helper/launchd.plist");
    const APP_INFO: &str = include_str!("../../Info.plist");
    const BUNDLE: &str = include_str!("../../tauri.lid-helper.mac.conf.json");

    #[test]
    fn the_app_and_the_helper_use_the_same_names() {
        let quoted = format!("\"{LABEL}\"");
        let element = format!("<string>{LABEL}</string>");
        assert_eq!(LABEL_C.to_str().unwrap(), LABEL);
        assert!(INSTALLED.ends_with(LABEL));
        assert!(HELPER.contains(&quoted) && HELPER_INFO.contains(&element) && HELPER_JOB.contains(&element));
        assert!(APP_INFO.contains(&format!("<key>{LABEL}</key>")) && BUNDLE.contains(&format!("Library/LaunchServices/{LABEL}")));
        let requests = format!(
            "REQUEST_ALLOW = {}, REQUEST_PREVENT = {}, REQUEST_REMOVE = {}",
            Request::Allow as u64,
            Request::Prevent as u64,
            Request::Remove as u64
        );
        assert!(HELPER.contains(&requests));
    }

    #[test]
    fn both_sides_ask_for_our_team() {
        for text in [HELPER_INFO, APP_INFO] {
            assert!(text.contains("certificate leaf[subject.OU] = \"PBF542K4U3\""));
        }
        assert!(HELPER.contains("certificate leaf[subject.OU] = \\\"PBF542K4U3\\\""));
    }
}
