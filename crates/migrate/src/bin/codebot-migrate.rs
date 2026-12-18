//! Support tool for the Electron to Tauri migration (`69bec9a41:docs/rust-migration/status/migration.md`).
//!
//! - `plan [--user-data DIR]`: what a run would do; writes nothing.
//! - `run [--user-data DIR] [--copy-to DIR] [--no-snapshot] [--keys system|none] [--origin ORIGIN]`: runs (or
//!   resumes) the migration and prints the report.
//! - `report [--data-folder DIR]`: prints the last report.
//! - `restore-snapshot [--user-data DIR] [--force]`: puts the rollback snapshot back (the replaced files are kept).
//!   Refused while the Electron app or the new app runs, and for an incomplete snapshot unless `--force` (then the
//!   files of a database with a missing part stay as they are).
//! - `seed-script [--data-folder DIR] --origin ORIGIN`: prints the renderer seed script of the last run (for
//!   checks; `--origin` is the new app's origin here).
//!
//! `--user-data` defaults to the Electron app's data folder of this user.
use std::path::PathBuf;
use std::process::ExitCode;

use codebot_migrate::engine::{self, KeySource, Mode, Options, Outcome};
use codebot_migrate::paths::{self, Env, Os};

fn usage() -> ExitCode {
    eprintln!("usage: codebot-migrate plan|run|report|restore-snapshot|seed-script [--user-data DIR] [--copy-to DIR] [--no-snapshot] [--keys system|none] [--origin ORIGIN] [--data-folder DIR] [--force]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else { return usage() };
    let mut user_data: Option<PathBuf> = None;
    let mut copy_to: Option<PathBuf> = None;
    let mut data_folder: Option<PathBuf> = None;
    let mut snapshot = true;
    let mut force = false;
    let mut keys = "system".to_owned();
    let mut origin = paths::ELECTRON_RENDERER_ORIGIN.to_owned();
    while let Some(flag) = args.next() {
        let mut value = || args.next();
        match flag.as_str() {
            "--user-data" => user_data = value().map(PathBuf::from),
            "--copy-to" => copy_to = value().map(PathBuf::from),
            "--data-folder" => data_folder = value().map(PathBuf::from),
            "--no-snapshot" => snapshot = false,
            "--force" => force = true,
            "--keys" => keys = value().unwrap_or_default(),
            "--origin" => origin = value().unwrap_or_default(),
            _ => return usage(),
        }
    }
    let Some(user_data) = user_data.or_else(|| paths::electron_user_data(Os::current(), &Env::from_process(), None)) else {
        eprintln!("cannot find the Electron data folder; give --user-data");
        return ExitCode::from(2);
    };
    match command.as_str() {
        "plan" => {
            println!("{}", serde_json::to_string_pretty(&engine::plan(&user_data)).unwrap_or_default());
            ExitCode::SUCCESS
        }
        "run" => {
            let mut options = Options::in_place(user_data);
            options.renderer_origin = origin;
            options.mode = match copy_to {
                Some(target) => Mode::CopyTo(target),
                None => Mode::InPlace { snapshot },
            };
            options.keys = match keys.as_str() {
                // The user asked for the Electron app's own keys: this run may read the key store (review W-11).
                "system" => {
                    codebot_os::system_key_store::allow_system_key_store();
                    KeySource::System { app_name: engine::ELECTRON_APP_NAME.to_owned() }
                }
                "none" => KeySource::Skip,
                _ => return usage(),
            };
            match engine::run(&options) {
                Outcome::Migrated(report) => {
                    print!("{}", report.text());
                    if report.ok() { ExitCode::SUCCESS } else { ExitCode::from(1) }
                }
                Outcome::AlreadyDone { id } => {
                    println!("already migrated ({id})");
                    ExitCode::SUCCESS
                }
                Outcome::NothingToMigrate => {
                    println!("no Electron data in {}", options.source.display());
                    ExitCode::SUCCESS
                }
                Outcome::Blocked(why) => {
                    eprintln!("blocked: {why}");
                    ExitCode::from(3)
                }
                Outcome::Interrupted(why) => {
                    eprintln!("interrupted (run again to resume): {why}");
                    ExitCode::from(4)
                }
            }
        }
        "report" => {
            let folder = data_folder.unwrap_or(user_data);
            match std::fs::read_to_string(folder.join("migration").join(engine::REPORT_TEXT)) {
                Ok(text) => {
                    print!("{text}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("no report: {error}");
                    ExitCode::from(1)
                }
            }
        }
        "seed-script" => {
            let folder = data_folder.unwrap_or(user_data);
            let Some(id) = engine::finished_run(&folder) else {
                eprintln!("no finished migration in {}", folder.display());
                return ExitCode::from(1);
            };
            match codebot_migrate::renderer::seed_script(&folder.join("migration"), &id, &[origin.as_str()]) {
                Some(script) => {
                    print!("{script}");
                    ExitCode::SUCCESS
                }
                None => {
                    eprintln!("nothing to seed");
                    ExitCode::from(1)
                }
            }
        }
        "restore-snapshot" => match engine::restore_snapshot_with(&user_data, engine::RestoreOptions { allow_partial: force }) {
            Ok(done) => {
                println!("{}", serde_json::to_string_pretty(&done).unwrap_or_default());
                if done.failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) }
            }
            Err(why) => {
                eprintln!("{why}");
                ExitCode::from(1)
            }
        },
        _ => usage(),
    }
}
