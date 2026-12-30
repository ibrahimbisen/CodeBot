//! codebot-os: OS services (plan section 3, S4), leaf parts that need no windowing shell.
//! See 69bec9a41:docs/rust-migration/os-services.md for the koffi table and what is left to the Tauri shell.

pub mod heap;
pub mod host;
pub mod idle;
pub mod launcher;
#[cfg(any(target_os = "linux", feature = "linux-secrets"))]
pub mod linux;
pub mod machine;
/// Every GPU and every real drive (the lists of the machine reading).
pub mod machine_devices;
pub mod memory;
/// Child processes with extra file descriptors passed like Node does on Windows (the control pipe of a local server).
pub mod node_spawn;
pub mod notify;
pub mod notify_click;
pub mod process_use;
pub mod resource;
pub mod safe_storage;
#[cfg(any(target_os = "linux", feature = "linux-secrets"))]
pub mod secret_bus;
pub mod secrets;
/// The permission of the process to use the system key stores (off in tests, tools and recorders).
pub mod system_key_store;
pub mod test_mode;
pub mod test_sink;
#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub mod windows_gpu;
