use std::fs::File;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use super::package::{open_plain, program_hash, read_program};
use super::installed_folder;
use crate::before_sign_in::PROGRAM;
use crate::release::{Release, listed_hash};
use crate::rules::{ALLOWED_FILE, Allowed, Proof, SERVICE_PROGRAM};

const NEXT_PROGRAM: &str = "next-codebot-lock-screen-service.exe";
const PREVIOUS_PREFIX: &str = "previous-";

pub(crate) fn installed_hash() -> Option<String> {
    program_hash(&open_plain(&installed_folder()?.join(SERVICE_PROGRAM))?)
}

pub(crate) fn remove_leftovers(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == NEXT_PROGRAM || name.starts_with(PREVIOUS_PREFIX) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn write_through(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn replace_program(name: &str, release: &Release, app_folder: &Path, folder: &Path) -> Result<(), String> {
    let listed = release.hash_of(name).ok_or("the list has no service program")?;
    let bytes = read_program(&app_folder.join(name)).ok_or("the new service program was not read")?;
    if listed_hash(bytes.clone()) != listed {
        return Err("the new service program is not the one of the release".into());
    }
    let next = folder.join(NEXT_PROGRAM);
    write_through(&next, &bytes).map_err(|error| format!("the new service program was not written: {error}"))?;
    let works = Command::new(&next).arg("check").creation_flags(CREATE_NO_WINDOW.0).status().is_ok_and(|status| status.success());
    if !works {
        let _ = std::fs::remove_file(&next);
        return Err("the new service program does not start".into());
    }
    let program = folder.join(name);
    let since = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis());
    let previous = folder.join(format!("{PREVIOUS_PREFIX}{since}.exe"));
    std::fs::rename(&program, &previous).map_err(|error| format!("the service program was not moved: {error}"))?;
    std::fs::rename(&next, &program).map_err(|error| {
        let _ = std::fs::rename(&previous, &program);
        format!("the new service program was not put in place: {error}")
    })
}

pub(crate) fn write_record(folder: &Path, allowed: &Allowed) -> Result<(), String> {
    let record = serde_json::to_vec_pretty(&allowed.to_json()).map_err(|error| error.to_string())?;
    let next = folder.join(format!("{ALLOWED_FILE}.next"));
    write_through(&next, &record).and_then(|()| std::fs::rename(&next, folder.join(ALLOWED_FILE))).map_err(|error| format!("the record was not written: {error}"))
}

pub(crate) fn adopt(allowed: &Allowed, release: &Release, app_hash: &str, app_publisher: Option<&str>) -> Result<(Allowed, bool), String> {
    let folder = installed_folder().ok_or("the Program Files folder was not found")?;
    let app_folder = Path::new(&allowed.app).parent().ok_or("the folder of the app was not found")?;
    let replaced = installed_hash().as_deref() != release.hash_of(SERVICE_PROGRAM);
    if replaced {
        replace_program(SERVICE_PROGRAM, release, app_folder, &folder)?;
    }
    // The program for access before sign-in does not run while the app of the owner does, so its file can be
    // changed here.
    let reach = folder.join(PROGRAM);
    if reach.is_file() && open_plain(&reach).and_then(|file| program_hash(&file)).as_deref() != release.hash_of(PROGRAM) {
        replace_program(PROGRAM, release, app_folder, &folder)?;
    }
    let proof = app_publisher.map_or_else(|| Proof::Hash(app_hash.to_string()), |name| Proof::Publisher(name.to_string()));
    let next = Allowed { proof, floor: Some(release.version), ..allowed.clone() };
    if next != *allowed {
        write_record(&folder, &next)?;
    }
    Ok((next, replaced))
}
