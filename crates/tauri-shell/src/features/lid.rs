use std::time::{Duration, Instant};

pub trait LidSwitch: Send + Sync {
    fn installed(&self) -> bool;
    fn turn_on(&self) -> Result<(), String>;
    fn turn_off(&self);
}

pub const CHECK: Duration = Duration::from_secs(5);
const RENEW: Duration = Duration::from_secs(20);
const LINGER: Duration = Duration::from_secs(120);
const DISPLAY_IDLE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reasons {
    pub keep_awake: bool,
    pub serving: bool,
    pub agents_work: bool,
}

impl Reasons {
    fn any(self) -> bool {
        self.keep_awake || self.serving || self.agents_work
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    Prevent,
    Allow,
}

#[derive(Debug, Default)]
pub struct Lease {
    last_reason: Option<Instant>,
    sent: Option<Instant>,
}

impl Lease {
    pub fn step(&mut self, switch_on: bool, on_charger: bool, reasons: Reasons, now: Instant) -> Step {
        if reasons.any() {
            self.last_reason = Some(now);
        }
        let reason = self.last_reason.is_some_and(|last| now.duration_since(last) < LINGER);
        if !(switch_on && on_charger && reason) {
            return if self.sent.take().is_some() { Step::Allow } else { Step::Nothing };
        }
        if self.sent.is_some_and(|sent| now.duration_since(sent) < RENEW) {
            return Step::Nothing;
        }
        self.sent = Some(now);
        Step::Prevent
    }

    pub fn holding(&self) -> bool {
        self.sent.is_some()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Display {
    pub lid_closed: bool,
    pub lid_just_closed: bool,
    pub only_built_in: bool,
    pub awake: bool,
    pub remote_control: bool,
    pub input_idle: Duration,
}

pub fn turn_display_off(display: Display) -> bool {
    display.lid_closed
        && display.only_built_in
        && display.awake
        && !display.remote_control
        && (display.lid_just_closed || display.input_idle >= DISPLAY_IDLE)
}

#[cfg(target_os = "macos")]
pub use mac::{create, on_exit, start};

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use objc2_foundation::NSString;
    use tauri::{AppHandle, Manager};

    use super::super::lid_helper::{self, Request};
    use super::{CHECK, Display, Lease, LidSwitch, Reasons, Step, turn_display_off};

    static HOLDING: AtomicBool = AtomicBool::new(false);
    static WATCHING: AtomicBool = AtomicBool::new(false);

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOServiceMatching(name: *const std::ffi::c_char) -> *mut c_void;
        fn IOServiceGetMatchingService(port: u32, matching: *mut c_void) -> u32;
        fn IORegistryEntryCreateCFProperty(entry: u32, key: *const c_void, allocator: *const c_void, options: u32) -> *const c_void;
        fn IOObjectRelease(object: u32) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFGetTypeID(value: *const c_void) -> usize;
        fn CFBooleanGetTypeID() -> usize;
        fn CFBooleanGetValue(value: *const c_void) -> u8;
        fn CFRelease(value: *const c_void);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayIsBuiltin(display: u32) -> u32;
        fn CGDisplayIsAsleep(display: u32) -> u32;
        fn CGEventSourceSecondsSinceLastEventType(source: i32, kind: u32) -> f64;
    }

    fn lid_closed() -> Option<bool> {
        let key = NSString::from_str("AppleClamshellState");
        unsafe {
            let domain = IOServiceGetMatchingService(0, IOServiceMatching(c"IOPMrootDomain".as_ptr()));
            if domain == 0 {
                return None;
            }
            let value = IORegistryEntryCreateCFProperty(domain, (&*key as *const NSString).cast(), std::ptr::null(), 0);
            IOObjectRelease(domain);
            if value.is_null() {
                return None;
            }
            let closed = (CFGetTypeID(value) == CFBooleanGetTypeID()).then(|| CFBooleanGetValue(value) != 0);
            CFRelease(value);
            closed
        }
    }

    fn has_lid() -> bool {
        lid_closed().is_some()
    }

    struct Helper;

    impl LidSwitch for Helper {
        fn installed(&self) -> bool {
            lid_helper::installed()
        }

        fn turn_on(&self) -> Result<(), String> {
            lid_helper::install()
        }

        fn turn_off(&self) {
            HOLDING.store(false, Ordering::SeqCst);
            if lid_helper::installed() && !lid_helper::send(Request::Remove) {
                tracing::warn!("The sleep helper did not answer, so it was not removed.");
            }
        }
    }

    pub fn create() -> Option<Box<dyn LidSwitch>> {
        (!cfg!(test) && lid_helper::bundled() && has_lid()).then(|| Box::new(Helper) as Box<dyn LidSwitch>)
    }

    pub fn start(app: &AppHandle) {
        let Some(started) = app.try_state::<super::super::Started>() else { return };
        watch(app);
        let handle = app.clone();
        started.behavior.subscribe(move || watch(&handle));
    }

    fn switch_on(app: &AppHandle) -> bool {
        app.try_state::<super::super::Started>().is_some_and(|started| started.behavior.keep_awake_lid_closed())
    }

    fn watch(app: &AppHandle) {
        if !switch_on(app) || WATCHING.swap(true, Ordering::SeqCst) {
            return;
        }
        let app = app.clone();
        let spawned = std::thread::Builder::new().name("codebot-lid".into()).spawn(move || {
            run(&app);
            WATCHING.store(false, Ordering::SeqCst);
            watch(&app);
        });
        if spawned.is_err() {
            WATCHING.store(false, Ordering::SeqCst);
        }
    }

    fn reasons(app: &AppHandle) -> Reasons {
        Reasons {
            keep_awake: app.try_state::<super::super::Started>().is_some_and(|started| started.behavior.keep_awake()),
            serving: super::super::power::serving(),
            agents_work: app
                .try_state::<std::sync::Arc<super::super::working::Working>>()
                .is_some_and(|working| !working.agents().is_empty()),
        }
    }

    fn run(app: &AppHandle) {
        let mut lease = Lease::default();
        let mut answered = true;
        let mut closed_before = lid_closed().unwrap_or(false);
        while switch_on(app) {
            let on_charger = !super::super::power::on_battery_power();
            match lease.step(true, on_charger, reasons(app), Instant::now()) {
                Step::Nothing => {}
                Step::Allow => {
                    HOLDING.store(false, Ordering::SeqCst);
                    lid_helper::send(Request::Allow);
                    tracing::info!("The computer sleeps again when the lid closes.");
                }
                Step::Prevent => {
                    let done = lid_helper::send(Request::Prevent);
                    if done && !HOLDING.swap(true, Ordering::SeqCst) {
                        tracing::info!("The computer stays awake with the lid closed.");
                    }
                    if !done && answered {
                        tracing::warn!("The sleep helper does not answer: the computer sleeps when the lid closes.");
                    }
                    answered = done;
                }
            }
            let closed = lid_closed().unwrap_or(false);
            if lease.holding() && closed {
                let remote_control = app
                    .try_state::<super::super::Started>()
                    .is_some_and(|started| started.tray.remote_controlled());
                if turn_display_off(display(closed, !closed_before, remote_control)) {
                    let _ = std::process::Command::new("/usr/bin/pmset").arg("displaysleepnow").status();
                }
            }
            closed_before = closed;
            std::thread::sleep(CHECK);
        }
    }

    fn display(lid_closed: bool, lid_just_closed: bool, remote_control: bool) -> Display {
        const COMBINED_SESSION: i32 = 0;
        const ANY_INPUT: u32 = u32::MAX;
        let mut displays = [0u32; 16];
        let mut count = 0u32;
        unsafe {
            if CGGetOnlineDisplayList(displays.len() as u32, displays.as_mut_ptr(), &mut count) != 0 {
                count = 0;
            }
            let online = &displays[..(count as usize).min(displays.len())];
            let idle = CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION, ANY_INPUT);
            Display {
                lid_closed,
                lid_just_closed,
                only_built_in: online.iter().all(|display| CGDisplayIsBuiltin(*display) != 0),
                awake: online.iter().any(|display| CGDisplayIsAsleep(*display) == 0),
                remote_control,
                input_idle: Duration::try_from_secs_f64(idle).unwrap_or_default(),
            }
        }
    }

    pub fn on_exit(relaunch: bool) {
        if !HOLDING.swap(false, Ordering::SeqCst) {
            return;
        }
        lid_helper::send(if relaunch { Request::Prevent } else { Request::Allow });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Reasons = Reasons { keep_awake: false, serving: false, agents_work: true };
    const NO_REASON: Reasons = Reasons { keep_awake: false, serving: false, agents_work: false };

    #[test]
    fn the_lease_needs_the_switch_the_charger_and_a_reason() {
        for (switch_on, on_charger, reasons, wanted) in [
            (true, true, WORK, Step::Prevent),
            (true, true, Reasons { serving: true, ..NO_REASON }, Step::Prevent),
            (true, true, Reasons { keep_awake: true, ..NO_REASON }, Step::Prevent),
            (false, true, WORK, Step::Nothing),
            (true, false, WORK, Step::Nothing),
            (true, true, NO_REASON, Step::Nothing),
        ] {
            assert_eq!(Lease::default().step(switch_on, on_charger, reasons, Instant::now()), wanted, "{switch_on} {on_charger} {reasons:?}");
        }
    }

    #[test]
    fn the_lease_is_renewed_and_ends_at_once_without_the_charger() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut lease = Lease::default();
        assert_eq!(lease.step(true, true, WORK, start), Step::Prevent);
        assert_eq!(lease.step(true, true, WORK, after(5)), Step::Nothing);
        assert_eq!(lease.step(true, true, WORK, after(20)), Step::Prevent);
        assert_eq!(lease.step(true, false, WORK, after(25)), Step::Allow);
        assert!(!lease.holding());
        assert_eq!(lease.step(true, false, WORK, after(30)), Step::Nothing);
        assert_eq!(lease.step(true, true, WORK, after(35)), Step::Prevent);
    }

    #[test]
    fn a_short_pause_between_two_tasks_keeps_the_lease() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut lease = Lease::default();
        assert_eq!(lease.step(true, true, WORK, start), Step::Prevent);
        assert_eq!(lease.step(true, true, NO_REASON, after(119)), Step::Prevent);
        assert_eq!(lease.step(true, true, NO_REASON, after(120)), Step::Allow);
    }

    #[test]
    fn the_display_goes_off_only_under_a_closed_lid_that_nobody_uses() {
        let closed = Display {
            lid_closed: true,
            lid_just_closed: true,
            only_built_in: true,
            awake: true,
            remote_control: false,
            input_idle: Duration::ZERO,
        };
        assert!(turn_display_off(closed));
        assert!(!turn_display_off(Display { lid_just_closed: false, ..closed }));
        assert!(turn_display_off(Display { lid_just_closed: false, input_idle: DISPLAY_IDLE, ..closed }));
        assert!(!turn_display_off(Display { lid_closed: false, ..closed }));
        assert!(!turn_display_off(Display { only_built_in: false, ..closed }));
        assert!(!turn_display_off(Display { awake: false, ..closed }));
        assert!(!turn_display_off(Display { remote_control: true, ..closed }));
    }
}
