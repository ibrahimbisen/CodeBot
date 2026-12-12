use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub const FILE: &str = ".codebot/actions.json";

const MAX_SCRIPTS: usize = 30;
const ID_LIMIT: usize = 64;
const NAME_LIMIT: usize = 60;
const COMMAND_LIMIT: usize = 4_000;
const RUN_AS: [&str; 2] = ["terminal", "server"];

fn file_of(folder: &str) -> Result<PathBuf, String> {
    let path = Path::new(folder);
    if !path.is_absolute() || !path.is_dir() {
        return Err(format!("The folder {folder} does not exist."));
    }
    Ok(path.join(FILE))
}

fn text(value: &Value, key: &str, limit: usize) -> String {
    value.get(key).and_then(Value::as_str).map(str::trim).unwrap_or_default().chars().take(limit).collect()
}

fn slug(name: &str) -> String {
    let mut slug = String::new();
    for character in name.to_lowercase().chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-').chars().take(ID_LIMIT).collect::<String>();
    if slug.is_empty() { "script".to_string() } else { slug }
}

fn script_of(value: &Value, taken: &mut Vec<String>) -> Option<Value> {
    let name = text(value, "name", NAME_LIMIT);
    let command = text(value, "command", COMMAND_LIMIT);
    if name.is_empty() || command.is_empty() {
        return None;
    }
    let mut id = text(value, "id", ID_LIMIT);
    if id.is_empty() {
        id = slug(&name);
    }
    let base = id.clone();
    let mut number = 2;
    while taken.contains(&id) {
        id = format!("{base}-{number}");
        number += 1;
    }
    taken.push(id.clone());
    let run_as = value.get("runAs").and_then(Value::as_str).filter(|run_as| RUN_AS.contains(run_as)).unwrap_or("terminal");
    Some(json!({ "id": id, "name": name, "command": command, "runAs": run_as }))
}

pub fn normalize(value: &Value) -> Value {
    let mut taken = Vec::new();
    let scripts: Vec<Value> = value
        .get("scripts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|script| script_of(script, &mut taken))
        .take(MAX_SCRIPTS)
        .collect();
    let setup = value
        .get("setupScriptId")
        .and_then(Value::as_str)
        .filter(|id| scripts.iter().any(|script| script["id"].as_str() == Some(id)))
        .map(str::to_string);
    let run_setup = setup.is_some() && value.get("runSetupOnNewChat").and_then(Value::as_bool) == Some(true);
    json!({ "scripts": scripts, "setupScriptId": setup, "runSetupOnNewChat": run_setup })
}

pub fn read(folder: &str) -> Result<Value, String> {
    let file = file_of(folder)?;
    let value = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str::<Value>(&text)
            .map_err(|error| format!("{} is not valid JSON: {error}", file.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Object(Map::new()),
        Err(error) => return Err(format!("{} could not be read: {error}", file.display())),
    };
    Ok(normalize(&value))
}

pub fn save(folder: &str, value: &Value) -> Result<Value, String> {
    let file = file_of(folder)?;
    let normalized = normalize(value);
    let mut stored = match std::fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok()) {
        Some(Value::Object(object)) => object,
        _ => Map::new(),
    };
    for key in ["scripts", "setupScriptId", "runSetupOnNewChat"] {
        stored.insert(key.to_string(), normalized[key].clone());
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("{} could not be made: {error}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(&Value::Object(stored)).map_err(|error| error.to_string())?;
    let partial = file.with_extension("json.tmp");
    std::fs::write(&partial, format!("{text}\n"))
        .and_then(|()| std::fs::rename(&partial, &file))
        .map_err(|error| format!("{} could not be saved: {error}", file.display()))?;
    Ok(normalized)
}

pub fn find<'a>(scripts: &'a Value, id_or_name: &str) -> Option<&'a Value> {
    let wanted = id_or_name.trim().to_lowercase();
    let list = scripts.get("scripts").and_then(Value::as_array)?;
    list.iter()
        .find(|script| script["id"].as_str() == Some(id_or_name.trim()))
        .or_else(|| list.iter().find(|script| script["name"].as_str().is_some_and(|name| name.to_lowercase() == wanted)))
}
