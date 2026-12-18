//! First-run migration from the Electron app to the Tauri app (decision D6, `69bec9a41:docs/rust-migration/status/migration.md`).
//!
//! The Tauri app keeps the Electron data folder in place (`paths::electron_user_data`) and reads every app file with
//! the same formats, so most data needs no copy. The migration, run once before the core opens anything:
//! - refuses to run while the Electron app runs on the folder (`electron_lock`);
//! - lists the folder (`inventory`) and takes a verified rollback snapshot of the app's state files
//!   (`copy`, SHA-256 of each file; clones on APFS);
//! - checks each SQLite database on a scratch copy (`sqlite_check`);
//! - proves that every sealed secret opens with the reused keys (`secrets`), without sealing anything again;
//! - reads the renderer's localStorage and IndexedDB out of Chromium's LevelDB (`leveldb`, `chromium`, `renderer`)
//!   for the new webview, and lists the browser partitions (`browser_profiles`);
//! - writes a journal after each step (resume after a crash) and a report.
//!
//! It never deletes or changes a file of the Electron app: the Electron app can open its folder again (rollback).
//! A copy mode (`Mode::CopyTo`) puts a verified copy in another folder instead, for the case the user chooses a
//! separate data folder.
pub mod browser_profiles;
pub mod chromium;
pub mod copy;
pub mod electron_lock;
pub mod engine;
pub mod fsutil;
pub mod indexeddb;
pub mod inventory;
pub mod js_string;
pub mod leveldb;
pub mod paths;
pub mod renderer;
pub mod report;
pub mod secrets;
pub mod sqlite_check;

pub use engine::{KeySource, Mode, Options, Outcome, run};
