//! Native work that fails with an error instead of ending the app: a Rust panic, or on macOS an Objective-C
//! exception, in `work` becomes `Err`. Use it for AppKit, WebKit and CoreGraphics calls that run on the main thread
//! (`run_on_main_thread`) or in a completion block, where a panic or an exception would stop the app.
use std::panic::{AssertUnwindSafe, catch_unwind};

pub fn guarded<T>(what: &str, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let caught = match catch_unwind(AssertUnwindSafe(|| objc_catch(work))) {
        Ok(Ok(result)) => return result,
        Ok(Err(exception)) => exception,
        Err(panic) => panic
            .downcast_ref::<&str>()
            .map(|text| format!("panic: {text}"))
            .or_else(|| {
                panic
                    .downcast_ref::<String>()
                    .map(|text| format!("panic: {text}"))
            })
            .unwrap_or_else(|| "panic".to_owned()),
    };
    tracing::warn!(what, error = %caught, "Native work failed.");
    Err(format!("{what} failed."))
}

#[cfg(target_os = "macos")]
/// `Ok(result)`, or `Err` with the text of an Objective-C exception.
fn objc_catch<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    match objc2::exception::catch(AssertUnwindSafe(work)) {
        Ok(result) => Ok(result),
        Err(Some(exception)) => Err(format!("Objective-C exception: {exception}")),
        Err(None) => Err("Objective-C exception".to_owned()),
    }
}

#[cfg(not(target_os = "macos"))]
fn objc_catch<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    Ok(work())
}
