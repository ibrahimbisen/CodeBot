use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use crate::{dialogs, shell, test_input, velm_save};

pub const TITLE: &str = "Save file";
const INVALID: &str = "The file to save is invalid.";

fn answer(saved: bool, path: Option<&Path>) -> Value {
    let name = path.filter(|_| saved).and_then(Path::file_name).map(|name| name.to_string_lossy().into_owned());
    json!({ "name": name })
}

#[tauri::command]
pub async fn page_save_file(
    app: AppHandle,
    webview: tauri::Webview,
    request: tauri::ipc::Request<'_>,
) -> Result<Value, String> {
    if !shell::is_app_window(webview.label()) {
        return Err("Rejected request outside the app windows.".to_owned());
    }
    let file = velm_save::parse(request.headers(), request.body()).map_err(|_| INVALID.to_owned())?;
    let downloads = app.path().download_dir().ok();
    let chosen: Mutex<Option<PathBuf>> = Mutex::default();
    let choose = |panel: dialogs::FileRequest| {
        let (app, chosen) = (&app, &chosen);
        async move {
            let panel = dialogs::FileRequest { title: Some(TITLE.to_owned()), ..panel };
            let path = match test_input::save_answer(panel.file_name.as_deref()) {
                Some(answer) => answer,
                None => dialogs::save(app, &panel).await?.map(PathBuf::from),
            };
            chosen.lock().unwrap_or_else(|error| error.into_inner()).clone_from(&path);
            Ok(path)
        }
    };
    let saved = velm_save::save(&file, downloads, choose, velm_save::write_from_command).await?;
    let path = chosen.into_inner().unwrap_or_else(|error| error.into_inner());
    Ok(answer(saved, path.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_learns_the_name_that_the_person_chose() {
        assert_eq!(answer(true, Some(Path::new("/tmp/My customers.csv"))), json!({ "name": "My customers.csv" }));
        assert_eq!(answer(false, None), json!({ "name": null }));
        assert_eq!(answer(false, Some(Path::new("/tmp/customers.csv"))), json!({ "name": null }));
    }

    #[test]
    fn the_title_matches_the_english_catalog() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en/dialog.ts");
        let catalog = std::fs::read_to_string(path).unwrap();
        let key = "dialog.saveFile";
        assert!(catalog.contains(&format!("\"{key}\": \"{TITLE}\"")), "{key} changed");
    }
}
