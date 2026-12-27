//! Power: port of `src/main/keep-awake.ts` with the `powerMonitor` and `powerSaveBlocker` use of `src/main/index.ts`
//! (`KeepAwake`, `on-ac`, `on-battery`) and `src/main/routine-wake.ts` (`RoutineWake` on `suspend` and `resume`).
//!
//! - Keep awake: while the setting is on, and on battery only when "also on battery" is on, the computer does not
//!   sleep when idle (Electron's `prevent-app-suspension` blocker: an IOKit `NoIdleSleepAssertion` on macOS, an
//!   `ExecutionRequired` power request on Windows; Linux does not offer the setting). The battery state is read every
//!   10 seconds (Electron's `on-ac` and `on-battery` events).
//! - Sleep and wake (macOS `NSWorkspace` sleep notifications, Windows suspend and resume notifications): the routine
//!   timer of the core stops before the sleep (`workflows:scheduler.suspend`) and goes on after the wake once the
//!   computer is online for two reads 2 seconds apart, at the latest after 2 minutes (`workflows:scheduler.resume`).
//!   A sleep without a wake event resumes after 10 minutes. Linux sends no sleep events to the shell yet.
//! - Serve awake (macOS): while the host serves on its Signal service (published as a server), the app holds an
//!   `NSProcessInfo` activity. Without it, App Nap throttles the app when no window shows (screen saver, display
//!   sleep, lock screen), and the host's Signal connection and its peers stop to answer. The activity also stops idle
//!   system sleep (on battery only when "also on battery" is on). The display can sleep.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

/// The host serves on its Signal service (the listener of `codebot_team_webrtc::set_serving_listener`).
static SERVING: AtomicBool = AtomicBool::new(false);

/// The host started (`true`) or stopped (`false`) to serve: the serve activity follows.
pub fn set_serving(app: &AppHandle, on: bool) {
    SERVING.store(on, Ordering::SeqCst);
    if let Some(power) = app.try_state::<Power>() {
        power.sync_serve_awake(app);
    }
}

pub fn sync(app: &AppHandle) {
    if let Some(power) = app.try_state::<Power>() {
        power.sync_keep_awake(app);
    }
}

pub fn serving() -> bool {
    SERVING.load(Ordering::SeqCst)
}

/// The serve activity's rule: `None` when the host does not serve; else whether idle system sleep stops too.
pub fn serve_hold(serving: bool, on_battery_too: bool, on_battery: bool) -> Option<bool> {
    serving.then_some(on_battery_too || !on_battery)
}

/// The activity of the host while it serves.
#[derive(Default)]
pub struct ServeAwake {
    activity: Mutex<Option<(bool, Activity)>>,
}

impl ServeAwake {
    /// Starts, changes or stops the activity; answers the log line of a change.
    pub fn sync(&self, wanted: Option<bool>) -> Option<&'static str> {
        let mut activity = self.activity.lock().unwrap_or_else(|e| e.into_inner());
        if activity.as_ref().map(|(no_sleep, _)| *no_sleep) == wanted {
            return None;
        }
        // The old activity ends after the new one starts, so that there is no gap.
        let old = activity.take();
        *activity = wanted.map(|no_sleep| (no_sleep, Activity::start(no_sleep)));
        drop(old);
        Some(match wanted {
            Some(true) => "The host serves: the app stays out of App Nap and the computer does not sleep when idle.",
            Some(false) => "The host serves: the app stays out of App Nap; the computer can sleep on battery.",
            None => "The host does not serve: the app and the computer can rest.",
        })
    }

    #[cfg(test)]
    fn holding(&self) -> Option<bool> {
        self.activity.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(no_sleep, _)| *no_sleep)
    }
}

/// `[NSProcessInfo beginActivityWithOptions:reason:]`; dropping it is `endActivity:`.
struct Activity {
    #[cfg(target_os = "macos")]
    token: Option<objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2::runtime::NSObjectProtocol>>>,
}

// The activity token is only kept and given back to `endActivity:`, which any thread may call.
#[allow(unsafe_code)]
unsafe impl Send for Activity {}

const SERVE_REASON: &str = "CodeBot serves this computer to its team";

impl Activity {
    fn start(no_sleep: bool) -> Self {
        #[cfg(target_os = "macos")]
        {
            use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
            // Not in tests: a test must not change the power state of the computer that runs it.
            if cfg!(test) {
                return Self { token: None };
            }
            let options = if no_sleep {
                NSActivityOptions::UserInitiated
            } else {
                NSActivityOptions::UserInitiatedAllowingIdleSystemSleep
            };
            let reason = NSString::from_str(SERVE_REASON);
            Self { token: Some(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &reason)) }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (no_sleep, SERVE_REASON);
            Self {}
        }
    }
}

impl Drop for Activity {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(token) = self.token.take() {
            // The token came from `beginActivityWithOptions:reason:`.
            unsafe { objc2_foundation::NSProcessInfo::processInfo().endActivity(&token) };
        }
    }
}

/// `KeepAwake.sync`'s rule.
pub fn hold(enabled: bool, on_battery_too: bool, on_battery: bool) -> bool {
    enabled && (on_battery_too || !on_battery)
}

/// The keep-awake blocker (`KeepAwake`).
#[derive(Default)]
pub struct KeepAwake {
    blocker: Mutex<Option<Blocker>>,
}

impl KeepAwake {
    /// `sync`: starts or stops the blocker; answers the log line of a change.
    pub fn sync(&self, enabled: bool, on_battery_too: bool, on_battery: bool) -> Option<&'static str> {
        let mut blocker = self.blocker.lock().unwrap_or_else(|e| e.into_inner());
        let wanted = hold(enabled, on_battery_too, on_battery);
        if wanted && blocker.is_none() {
            *blocker = Some(Blocker::start(Stays::App));
            Some("Keeping this computer awake.")
        } else if !wanted && blocker.is_some() {
            *blocker = None;
            Some("Letting this computer sleep.")
        } else {
            None
        }
    }

    #[cfg(test)]
    fn holding(&self) -> bool {
        self.blocker.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }
}

static DISPLAY: Mutex<Option<Blocker>> = Mutex::new(None);

pub fn hold_display(wanted: bool) {
    let mut blocker = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    if cfg!(target_os = "macos") && wanted != blocker.is_some() {
        *blocker = wanted.then(|| Blocker::start(Stays::Display));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stays {
    App,
    Display,
}

/// `powerSaveBlocker.start("prevent-app-suspension")` or, on macOS, `"prevent-display-sleep"`; dropping it is
/// `powerSaveBlocker.stop(id)`.
struct Blocker {
    #[cfg(target_os = "macos")]
    assertion: Option<u32>,
    #[cfg(windows)]
    request: Option<isize>,
}

const BLOCKER_REASON: &str = "CodeBot keeps this computer awake";

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod iokit {
    use objc2_foundation::NSString;
    use std::ffi::c_void;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        pub fn IOPMAssertionCreateWithName(kind: *const c_void, level: u32, name: *const c_void, id: *mut u32) -> i32;
        pub fn IOPMAssertionRelease(id: u32) -> i32;
        pub fn IOPSCopyPowerSourcesInfo() -> *const c_void;
        pub fn IOPSGetProvidingPowerSourceType(blob: *const c_void) -> *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        pub fn CFRelease(value: *const c_void);
    }

    /// `kIOPMAssertionTypeNoIdleSleep` or `kIOPMAssertionTypeNoDisplaySleep` at `kIOPMAssertionLevelOn` (what
    /// Chromium's `prevent-app-suspension` and `prevent-display-sleep` take).
    pub fn create(display: bool, reason: &str) -> Option<u32> {
        let kind = NSString::from_str(if display { "NoDisplaySleepAssertion" } else { "NoIdleSleepAssertion" });
        let name = NSString::from_str(reason);
        let mut id = 0u32;
        let result = unsafe {
            IOPMAssertionCreateWithName((&*kind as *const NSString).cast(), 255, (&*name as *const NSString).cast(), &mut id)
        };
        (result == 0).then_some(id)
    }

    pub fn release(id: u32) {
        unsafe {
            IOPMAssertionRelease(id);
        }
    }

    /// `powerMonitor.isOnBatteryPower()`: the providing power source is `kIOPMBatteryPowerKey`.
    pub fn on_battery() -> bool {
        unsafe {
            let info = IOPSCopyPowerSourcesInfo();
            if info.is_null() {
                return false;
            }
            let kind = IOPSGetProvidingPowerSourceType(info);
            let battery = !kind.is_null() && (*kind.cast::<NSString>()).to_string() == "Battery Power";
            CFRelease(info);
            battery
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Power::{
        GetSystemPowerStatus, PowerClearRequest, PowerCreateRequest, PowerRequestExecutionRequired, PowerSetRequest,
        SYSTEM_POWER_STATUS,
    };
    use windows::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
    use windows::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
    use windows::core::PWSTR;

    /// A power request of the kind Chromium takes for `prevent-app-suspension`.
    pub fn create(reason: &str) -> Option<isize> {
        let mut text: Vec<u16> = reason.encode_utf16().chain(std::iter::once(0)).collect();
        let context = REASON_CONTEXT {
            Version: POWER_REQUEST_CONTEXT_VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(text.as_mut_ptr()) },
        };
        let handle = unsafe { PowerCreateRequest(&context) }.ok()?;
        if unsafe { PowerSetRequest(handle, PowerRequestExecutionRequired) }.is_err() {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        }
        Some(handle.0 as isize)
    }

    pub fn release(raw: isize) {
        let handle = HANDLE(raw as *mut core::ffi::c_void);
        unsafe {
            let _ = PowerClearRequest(handle, PowerRequestExecutionRequired);
            let _ = CloseHandle(handle);
        }
    }

    /// `isOnBatteryPower`: the AC line is off.
    pub fn on_battery() -> bool {
        let mut status = SYSTEM_POWER_STATUS::default();
        unsafe { GetSystemPowerStatus(&mut status) }.is_ok() && status.ACLineStatus == 0
    }
}

impl Blocker {
    fn start(stays: Stays) -> Self {
        let display = stays == Stays::Display;
        #[cfg(target_os = "macos")]
        return Self { assertion: iokit::create(display, BLOCKER_REASON) };
        #[cfg(windows)]
        return Self { request: (!display).then(|| win::create(BLOCKER_REASON)).flatten() };
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = (display, BLOCKER_REASON);
            Self {}
        }
    }
}

impl Drop for Blocker {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(id) = self.assertion.take() {
            iokit::release(id);
        }
        #[cfg(windows)]
        if let Some(request) = self.request.take() {
            win::release(request);
        }
    }
}

/// The display of this Mac does not sleep while this lives.
#[cfg(target_os = "macos")]
pub struct DisplayOn(Option<u32>);

#[cfg(target_os = "macos")]
impl DisplayOn {
    pub fn start() -> Self {
        Self(iokit::create(true, "A person at another computer watches this screen"))
    }
}

#[cfg(target_os = "macos")]
impl Drop for DisplayOn {
    fn drop(&mut self) {
        if let Some(id) = self.0.take() {
            iokit::release(id);
        }
    }
}

/// Turns on a display that sleeps (`wakeRemoteDesktopScreen`). A Mac without a password then has no lock screen.
#[cfg(target_os = "macos")]
pub fn wake_display() {
    use std::process::{Command, Stdio};
    let wake = || {
        let mut command = Command::new("/usr/bin/caffeinate");
        command.args(["-u", "-t", "5"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Err(error) = command.status() {
            tracing::warn!(%error, "The display was not turned on.");
        }
    };
    std::thread::Builder::new().name("codebot-wake-display".into()).spawn(wake).ok();
}

/// `powerMonitor.isOnBatteryPower()`.
pub fn on_battery_power() -> bool {
    #[cfg(target_os = "macos")]
    return iokit::on_battery();
    #[cfg(windows)]
    return win::on_battery();
    #[cfg(not(any(target_os = "macos", windows)))]
    false
}

/// `RoutineWake`: the timing of the routine timer around a sleep.
pub struct RoutineWake {
    generation: AtomicU64,
    poll: Duration,
    online_reads: u32,
    max_wait: Duration,
    lost_resume: Duration,
}

/// What the routine timer gets.
pub trait Routines: Send + Sync + 'static {
    fn suspend(&self);
    fn resume(&self);
    fn online(&self) -> bool;
}

impl Default for RoutineWake {
    fn default() -> Self {
        Self::with_timing(Duration::from_secs(2), 2, Duration::from_secs(120), Duration::from_secs(600))
    }
}

impl RoutineWake {
    pub fn with_timing(poll: Duration, online_reads: u32, max_wait: Duration, lost_resume: Duration) -> Self {
        Self { generation: AtomicU64::new(0), poll, online_reads, max_wait, lost_resume }
    }

    /// `suspend`: the timer stops; without a wake event it goes on after the lost-resume time.
    pub fn suspend(self: &Arc<Self>, routines: Arc<dyn Routines>) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        routines.suspend();
        let wake = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(wake.lost_resume);
            if wake.generation.load(Ordering::SeqCst) == generation {
                wake.resume(routines);
            }
        });
    }

    /// `resume`: the timer goes on after `online_reads` online reads in a row, or at the deadline.
    pub fn resume(self: &Arc<Self>, routines: Arc<dyn Routines>) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let wake = Arc::clone(self);
        std::thread::spawn(move || {
            let deadline = Instant::now() + wake.max_wait;
            let mut reads = 0;
            loop {
                if wake.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                reads = if routines.online() { reads + 1 } else { 0 };
                if reads >= wake.online_reads || Instant::now() >= deadline {
                    routines.resume();
                    return;
                }
                std::thread::sleep(wake.poll);
            }
        });
    }
}

/// The routine timer of the core.
struct CoreRoutines(AppHandle);

impl Routines for CoreRoutines {
    fn suspend(&self) {
        core_call(&self.0, "workflows:scheduler.suspend");
    }

    fn resume(&self) {
        core_call(&self.0, "workflows:scheduler.resume");
    }

    /// `net.isOnline()`: a route to the internet exists (a UDP `connect` only asks the routing table; it sends
    /// nothing).
    fn online(&self) -> bool {
        std::net::UdpSocket::bind(("0.0.0.0", 0)).and_then(|socket| socket.connect(("1.1.1.1", 53))).is_ok()
    }
}

fn core_call(app: &AppHandle, method: &'static str) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>().map(|state| Arc::clone(state.inner())) else { return };
    tauri::async_runtime::spawn(async move {
        if let Err(error) = core.request(method, serde_json::Value::Null).await {
            tracing::debug!(method, error = %error.message, "the core did not take the power event");
        }
    });
}

/// The power state of the app.
#[derive(Default)]
pub struct Power {
    pub keep_awake: KeepAwake,
    serve_awake: ServeAwake,
    wake: Arc<RoutineWake>,
    on_battery: AtomicBool,
}

impl Power {
    /// `syncKeepAwake` with the current settings and battery state; the serve activity follows them too.
    pub fn sync_keep_awake(&self, app: &AppHandle) {
        self.sync_serve_awake(app);
        let Some(started) = app.try_state::<super::Started>() else { return };
        let behavior = &started.behavior;
        let on_battery = self.on_battery.load(Ordering::SeqCst);
        if let Some(line) = self.keep_awake.sync(behavior.keep_awake(), behavior.keep_awake_on_battery(), on_battery) {
            tracing::info!("{line}");
        }
    }

    /// The serve activity with the serving state, the "also on battery" setting and the battery state.
    fn sync_serve_awake(&self, app: &AppHandle) {
        let on_battery_too = app.try_state::<super::Started>().is_some_and(|started| started.behavior.keep_awake_on_battery());
        let wanted = serve_hold(SERVING.load(Ordering::SeqCst), on_battery_too, self.on_battery.load(Ordering::SeqCst))
            .or_else(|| super::background_engine_on(app).then_some(false));
        if let Some(line) = self.serve_awake.sync(wanted) {
            tracing::info!("{line}");
        }
    }

    fn suspend(&self, app: &AppHandle) {
        super::run_marker::suspend();
        self.wake.suspend(Arc::new(CoreRoutines(app.clone())));
    }

    fn resume(&self, app: &AppHandle) {
        super::run_marker::resume();
        self.wake.resume(Arc::new(CoreRoutines(app.clone())));
        renew_signal_after_wake(app);
    }
}

/// How often the wake waits for a route to the internet, and for how long at most.
const WAKE_ONLINE_POLL: Duration = Duration::from_secs(1);
const WAKE_ONLINE_MAX: Duration = Duration::from_secs(90);

/// Waits until `online` answers `true`; answers `false` after `max`.
pub fn wait_until_online(poll: Duration, max: Duration, online: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + max;
    loop {
        if online() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(poll);
    }
}

/// After a wake: the Signal socket of the host is dead (the network went away in the sleep), but the page learns it
/// only at its next probe, up to 4.5 minutes later, and the phone cannot connect until then. When a route to the
/// internet is back, the host opens a new Signal socket at once, and so do the message services (Slack, Telegram and
/// the others).
fn renew_signal_after_wake(app: &AppHandle) {
    let app = app.clone();
    std::thread::Builder::new()
        .name("codebot-wake-signal".into())
        .spawn(move || {
            let online = wait_until_online(WAKE_ONLINE_POLL, WAKE_ONLINE_MAX, || CoreRoutines(app.clone()).online());
            core_call(&app, codebot_core::channels::messaging::RESUME);
            let Some(bridge) = crate::team_webrtc::bridge(&app) else { return };
            tracing::info!(online, "The computer woke: its Signal sockets open again.");
            codebot_team_webrtc::relay::renew_lent_signals();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = bridge.renew_signals().await {
                    tracing::debug!(%error, "the Signal socket was not renewed after the wake");
                }
            });
        })
        .ok();
}

/// How long a relaunched app stays out of App Nap and keeps the computer from idle sleep while it starts.
const RELAUNCH_HOLD: Duration = Duration::from_secs(180);

/// After a relaunch (an update or a restart, often asked from another computer while no one uses this one, the
/// screen locked or the display asleep): the app stays out of App Nap and the computer awake for 3 minutes, so the
/// start, the sign-in and the start of serving are not slowed down. The serve activity takes over when the host serves.
fn hold_after_relaunch() {
    if std::env::var_os(super::lifecycle::RELAUNCHED_ENV).is_none() {
        return;
    }
    tracing::info!("The app was relaunched: it stays awake while it starts.");
    let activity = Activity::start(true);
    std::thread::Builder::new()
        .name("codebot-relaunch-awake".into())
        .spawn(move || {
            std::thread::sleep(RELAUNCH_HOLD);
            drop(activity);
        })
        .ok();
}

/// Starts the power features (after `features::start`): keep awake now, after each settings change and on each
/// battery change; the sleep and wake events.
pub fn start(app: &AppHandle) {
    hold_after_relaunch();
    app.manage(Power::default());
    let power = app.state::<Power>();
    power.on_battery.store(on_battery_power(), Ordering::SeqCst);
    power.sync_keep_awake(app);
    if let Some(started) = app.try_state::<super::Started>() {
        let handle = app.clone();
        started.behavior.subscribe(move || handle.state::<Power>().sync_keep_awake(&handle));
    }
    let handle = app.clone();
    std::thread::Builder::new()
        .name("codebot-power".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(10));
            let power = handle.state::<Power>();
            let now = on_battery_power();
            if power.on_battery.swap(now, Ordering::SeqCst) != now {
                power.sync_keep_awake(&handle);
            }
        })
        .ok();
    sleep_events(app);
}

/// The end of the app: the blocker goes (`keepAwake.dispose()`).
pub fn stop(app: &AppHandle) {
    if let Some(power) = app.try_state::<Power>() {
        hold_display(false);
        power.keep_awake.sync(false, false, false);
        power.serve_awake.sync(None);
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn sleep_events(app: &AppHandle) {
    use block2::RcBlock;
    use objc2_app_kit::{NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillPowerOffNotification, NSWorkspaceWillSleepNotification};
    use objc2_foundation::NSNotification;
    use std::ptr::NonNull;

    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    for (name, sleeping) in [(unsafe { NSWorkspaceWillSleepNotification }, true), (unsafe { NSWorkspaceDidWakeNotification }, false)] {
        let handle = app.clone();
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            let power = handle.state::<Power>();
            if sleeping { power.suspend(&handle) } else { power.resume(&handle) }
        });
        // The observer lives as long as the app (the center keeps it).
        let observer = unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) };
        std::mem::forget(observer);
    }
    // Log out, restart and shut down (`powerMonitor.on("shutdown")`, which Electron takes from this notification).
    let block = RcBlock::new(|_: NonNull<NSNotification>| {
        super::run_marker::os_shutdown();
        super::start_attempts::os_shutdown();
    });
    let observer = unsafe { center.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceWillPowerOffNotification), None, None, &block) };
    std::mem::forget(observer);
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn sleep_events(app: &AppHandle) {
    use std::sync::OnceLock;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Power::{DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, PowerRegisterSuspendResumeNotification};
    use windows::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND};

    static APP: OnceLock<AppHandle> = OnceLock::new();
    static PARAMETERS: OnceLock<usize> = OnceLock::new();

    unsafe extern "system" fn callback(_context: *const core::ffi::c_void, kind: u32, _setting: *const core::ffi::c_void) -> u32 {
        if let Some(app) = APP.get() {
            let power = app.state::<Power>();
            match kind {
                PBT_APMSUSPEND => power.suspend(app),
                PBT_APMRESUMEAUTOMATIC => power.resume(app),
                _ => {}
            }
        }
        0
    }

    if APP.set(app.clone()).is_err() {
        return;
    }
    // The parameters stay for the life of the app.
    let parameters = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS { Callback: Some(callback), Context: std::ptr::null_mut() }));
    let _ = PARAMETERS.set(parameters as *mut _ as usize);
    let mut registration = std::ptr::null_mut();
    let result = unsafe {
        PowerRegisterSuspendResumeNotification(DEVICE_NOTIFY_CALLBACK, HANDLE((parameters as *mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS).cast()), &mut registration)
    };
    if result.0 != 0 {
        tracing::warn!(code = result.0, "the sleep and wake events are not available");
    }
}

/// Linux: logind's `PrepareForSleep` signal on the system bus (what Chromium's power monitor follows): `true` before
/// the sleep, `false` after the wake. Without logind (no system bus) there are no sleep events, as in Electron.
#[cfg(target_os = "linux")]
fn sleep_events(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = follow_logind(&app).await {
            tracing::info!(%error, "the sleep events of logind are not followed");
        }
    });
}

#[cfg(target_os = "linux")]
async fn follow_logind(app: &AppHandle) -> zbus::Result<()> {
    use futures_util::StreamExt;
    let connection = zbus::Connection::system().await?;
    let manager =
        zbus::Proxy::new(&connection, "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager").await?;
    let mut signals = manager.receive_signal("PrepareForSleep").await?;
    // Restart and shut down (`powerMonitor.on("shutdown")`: Chromium follows logind's `PrepareForShutdown`).
    let mut shutdowns = manager.receive_signal("PrepareForShutdown").await?;
    loop {
        tokio::select! {
            message = signals.next() => {
                let Some(message) = message else { return Ok(()) };
                let Ok(sleeping) = message.body().deserialize::<bool>() else { continue };
                let power = app.state::<Power>();
                if sleeping { power.suspend(app) } else { power.resume(app) }
            }
            message = shutdowns.next() => {
                let Some(message) = message else { return Ok(()) };
                if message.body().deserialize::<bool>().unwrap_or(false) {
                    super::run_marker::os_shutdown();
                    super::start_attempts::os_shutdown();
                }
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
fn sleep_events(_app: &AppHandle) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn the_keep_awake_rule() {
        assert!(hold(true, false, false));
        assert!(!hold(true, false, true), "on battery only when asked");
        assert!(hold(true, true, true));
        assert!(!hold(false, true, false));
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/keep-awake.ts")).unwrap();
        assert!(source.contains("const hold = this.#options.enabled() && (this.#options.onBatteryToo() || !this.#options.onBattery());"));
        assert!(source.contains("\"Keeping this computer awake.\"") && source.contains("\"Letting this computer sleep.\""));
    }

    #[test]
    fn the_blocker_starts_and_stops_once() {
        let keep = KeepAwake::default();
        assert_eq!(keep.sync(true, false, false), Some("Keeping this computer awake."));
        assert!(keep.holding());
        assert_eq!(keep.sync(true, false, false), None);
        assert_eq!(keep.sync(true, false, true), Some("Letting this computer sleep."));
        assert!(!keep.holding());
        assert_eq!(keep.sync(false, false, false), None);
    }

    #[test]
    fn the_serve_activity_follows_the_host_and_the_battery() {
        assert_eq!(serve_hold(false, true, false), None, "no activity while the host does not serve");
        assert_eq!(serve_hold(true, false, false), Some(true), "on power: no App Nap and no idle sleep");
        assert_eq!(serve_hold(true, false, true), Some(false), "on battery: no App Nap, but idle sleep");
        assert_eq!(serve_hold(true, true, true), Some(true), "on battery when asked");
        let serve = ServeAwake::default();
        assert!(serve.sync(Some(true)).is_some());
        assert_eq!(serve.holding(), Some(true));
        assert_eq!(serve.sync(Some(true)), None);
        assert!(serve.sync(Some(false)).is_some());
        assert_eq!(serve.holding(), Some(false));
        assert!(serve.sync(None).is_some());
        assert_eq!(serve.holding(), None);
        assert_eq!(serve.sync(None), None);
    }

    #[test]
    fn the_wake_waits_for_a_route_and_gives_up_at_the_limit() {
        let reads = AtomicUsize::new(0);
        let online = wait_until_online(Duration::from_millis(5), Duration::from_secs(5), || reads.fetch_add(1, Ordering::SeqCst) >= 3);
        assert!(online);
        assert_eq!(reads.load(Ordering::SeqCst), 4, "three offline reads, then the online one");
        assert!(!wait_until_online(Duration::from_millis(5), Duration::from_millis(30), || false), "no route: it still ends");
    }

    #[derive(Default)]
    struct Fake {
        suspended: AtomicUsize,
        resumed: AtomicUsize,
        online_after: AtomicUsize,
        reads: AtomicUsize,
    }

    impl Routines for Fake {
        fn suspend(&self) {
            self.suspended.fetch_add(1, Ordering::SeqCst);
        }
        fn resume(&self) {
            self.resumed.fetch_add(1, Ordering::SeqCst);
        }
        fn online(&self) -> bool {
            self.reads.fetch_add(1, Ordering::SeqCst) >= self.online_after.load(Ordering::SeqCst)
        }
    }

    fn wait_for(check: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !check() {
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn routines_wait_for_two_online_reads_after_the_wake() {
        let wake = Arc::new(RoutineWake::with_timing(Duration::from_millis(10), 2, Duration::from_secs(5), Duration::from_secs(60)));
        let fake = Arc::new(Fake::default());
        fake.online_after.store(3, Ordering::SeqCst);
        wake.suspend(fake.clone());
        assert_eq!(fake.suspended.load(Ordering::SeqCst), 1);
        wake.resume(fake.clone());
        wait_for(|| fake.resumed.load(Ordering::SeqCst) == 1);
        assert_eq!(fake.reads.load(Ordering::SeqCst), 5, "three offline reads, then two online ones");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(fake.resumed.load(Ordering::SeqCst), 1, "the lost-resume timer of the sleep was cancelled");
    }

    #[test]
    fn a_lost_wake_and_the_deadline_still_resume() {
        let wake = Arc::new(RoutineWake::with_timing(Duration::from_millis(10), 2, Duration::from_millis(40), Duration::from_millis(30)));
        let offline = Arc::new(Fake::default());
        offline.online_after.store(usize::MAX, Ordering::SeqCst);
        wake.suspend(offline.clone());
        wait_for(|| offline.resumed.load(Ordering::SeqCst) == 1);
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/routine-wake.ts")).unwrap();
        assert!(source.contains("const LOST_RESUME_MS = 10 * 60_000;"));
        assert!(source.contains("this.#pollMs = options.pollMs ?? 2_000;"));
        assert!(source.contains("this.#onlineReads = options.onlineReads ?? 2;"));
        assert!(source.contains("this.#maxWaitMs = options.maxWaitMs ?? 120_000;"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_battery_state_can_be_read() {
        let _ = on_battery_power();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_takes_the_request_to_keep_the_display_on() {
        assert!(DisplayOn::start().0.is_some());
    }
}
