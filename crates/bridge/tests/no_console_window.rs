//! The app is a window program on Windows (`windows_subsystem` of the shell): a console program that it starts opens a
//! terminal window of its own, unless the start asks for none. This test reads the source of every crate and fails for
//! a program start without `hide_console` (or the flag `CREATE_NO_WINDOW`) in the same function.
//!
//! A start that needs no flag (never on Windows, or a program with windows that the user must see) says why in a
//! comment on one of the 3 lines above it: `// No console flag: <reason>`.
use std::path::{Path, PathBuf};

/// Programs that exist on macOS and Linux only, and the Windows file manager.
const OTHER_PROGRAMS: [&str; 8] = ["\"/", "\"kill\"", "\"ps\"", "\"open\"", "\"uname\"", "\"osascript\"", "\"xdg-open\"", "\"explorer\""];
const FLAGS: [&str; 3] = ["hide_console(", "creation_flags(", "hide_window("];
const REASON: &str = "// No console flag: ";

fn rust_files(folder: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            // Tools of the developers (`src/bin`) and tests do not run in the app.
            if !path.ends_with("tests") && !path.ends_with("bin") {
                rust_files(&path, files);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") && !path.ends_with("tests.rs") {
            files.push(path);
        }
    }
}

/// The line numbers (from 1) of the program starts in `source` without the flag.
fn starts_without_flag(source: &str) -> Vec<usize> {
    let lines: Vec<&str> = source.lines().collect();
    let mut found = Vec::new();
    let mut in_tests = false;
    for (index, line) in lines.iter().enumerate() {
        // A test module of the file: from `#[cfg(test)]` (or `#[cfg(all(test, ...))]`) `mod x {` to its `}`.
        if line.starts_with("mod ") && line.ends_with('{') {
            in_tests = lines[index.saturating_sub(3)..index].iter().any(|above| above.starts_with("#[cfg(") && above.contains("test"));
        } else if *line == "}" {
            in_tests = false;
        }
        let code = line.trim_start();
        let Some((before, program)) = code.split_once("Command::new(") else { continue };
        let a_type_of_another_name = before.ends_with(|c: char| c.is_alphanumeric() || c == '_');
        if in_tests || code.starts_with("//") || a_type_of_another_name || OTHER_PROGRAMS.iter().any(|other| program.starts_with(other)) {
            continue;
        }
        let has_reason = lines[index.saturating_sub(3)..index].iter().any(|above| above.contains(REASON));
        // The rest of the function: to the next `fn`.
        let has_flag = lines[index..]
            .iter()
            .enumerate()
            .take_while(|(at, line)| *at == 0 || !line.contains("fn "))
            .any(|(_, line)| FLAGS.iter().any(|flag| line.contains(flag)));
        if !has_reason && !has_flag {
            found.push(index + 1);
        }
    }
    found
}

#[test]
fn every_program_start_asks_for_no_console_window() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates).unwrap().flatten() {
        // The browser spike is not part of the app.
        if entry.file_name() != "browser-spike" && entry.path().join("src").is_dir() {
            rust_files(&entry.path().join("src"), &mut files);
        }
    }
    assert!(files.len() > 100, "the crates were not found in {}", crates.display());
    let mut found = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        for line in starts_without_flag(&source) {
            found.push(format!("{}:{line}", file.strip_prefix(crates).unwrap().display()));
        }
    }
    found.sort();
    assert!(
        found.is_empty(),
        "these program starts open a terminal window on Windows. Call `codebot_bridge::process::hide_console`, or write \
         `{REASON}<reason>` above the start:\n{}",
        found.join("\n")
    );
}

#[test]
fn a_start_without_the_flag_is_found() {
    assert_eq!(starts_without_flag("fn a() {\n    Command::new(git).status();\n}\nfn b() {\n    hide_console(c);\n}\n"), [2]);
    assert!(starts_without_flag("fn a() {\n    let mut c = Command::new(git);\n    hide_console(&mut c);\n}\n").is_empty());
    assert!(starts_without_flag("fn a() {\n    // No console flag: macOS only.\n    Command::new(git).status();\n}\n").is_empty());
    assert!(starts_without_flag("fn a() {\n    Command::new(\"/bin/sh\").status();\n}\n").is_empty());
    assert!(starts_without_flag("#[cfg(test)]\nmod tests {\n    fn a() {\n        Command::new(git).status();\n    }\n}\n").is_empty());
    assert_eq!(starts_without_flag("#[cfg(test)]\nmod tests {\n}\nfn a() {\n    Command::new(git).status();\n}\n"), [5]);
}
