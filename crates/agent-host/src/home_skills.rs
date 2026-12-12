//! The `homeSkills.*` ports of the thread lifecycle (`src/backend/home-skills.ts`): the skill folders of the user's
//! home (`~/.agents/skills`) and of a workspace, read by `codebot-catalog` (the same code as the `catalog:skills.*`
//! routes of the Electron app). The home is the host's home (`os.homedir()` of the app, or the isolated home of a dev
//! run, see `crates/core/src/channels/agent.rs`). Owner: RT-WIRE3.
use crate::host::AgentHost;
use codebot_catalog::skills::{list_home_skills, skill_folder_names, user_skill_folder_names};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

const STOPPED: &str = "The agent service has stopped.";

/// Registers `homeSkills.listHomeSkills []`, `homeSkills.skillFolderNames [directory]` and
/// `homeSkills.userSkillFolderNames [directory]` for `scope`.
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    ports.answer(scope, "homeSkills.listHomeSkills", move |_| {
        let host = weak.upgrade().ok_or(STOPPED)?;
        Ok(home_skills(host.home()))
    });
    ports.answer(scope, "homeSkills.skillFolderNames", |request| {
        Ok(json!(skill_folder_names(Path::new(request.str_arg(0)?))))
    });
    ports.answer(scope, "homeSkills.userSkillFolderNames", |request| {
        Ok(json!(user_skill_folder_names(Path::new(request.str_arg(0)?))))
    });
}

/// The `skillLoads.skillLoadTokens [load, place]` port of the turn engine (`skillLoadTokens` of skill-loads.ts): the
/// size of the loaded skill's SKILL.md in tokens (4 bytes each), or `null` when no candidate file is found.
pub fn register_skill_load_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let weak = Arc::downgrade(host);
    host.ports().answer(scope, "skillLoads.skillLoadTokens", move |request| {
        let host = weak.upgrade().ok_or(STOPPED)?;
        Ok(skill_load_tokens(host.home(), request.arg(0), request.arg(1)))
    });
}

/// `skillLoadTokens(load, place)`.
pub fn skill_load_tokens(home: &Path, load: &Value, place: &Value) -> Value {
    const BYTES_PER_TOKEN: u64 = 4;
    for file in skill_file_candidates(home, load, place) {
        if let Ok(metadata) = std::fs::metadata(&file)
            && metadata.is_file()
        {
            return json!(metadata.len().div_ceil(BYTES_PER_TOKEN));
        }
    }
    Value::Null
}

/// `skillFileCandidates(load, place)`.
fn skill_file_candidates(home: &Path, load: &Value, place: &Value) -> Vec<std::path::PathBuf> {
    let field = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    let skill = field(load, "skill").unwrap_or_default();
    let workspace = field(place, "workspace");
    if let Some(path) = field(load, "path") {
        let path = match path.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => Path::new(&path).to_path_buf(),
        };
        if path.is_absolute() {
            return vec![path];
        }
        return field(place, "cwd").or(workspace).map(|base| vec![Path::new(&base).join(path)]).unwrap_or_default();
    }
    if skill.contains(':') {
        return Vec::new();
    }
    let folders = field(place, "provider")
        .and_then(|provider| codebot_catalog::providers::provider(&provider))
        .map(|provider| provider.skill_folders)
        .unwrap_or_default();
    let mut list: Vec<std::path::PathBuf> = match &workspace {
        Some(workspace) => folders.iter().map(|folder| Path::new(workspace).join(folder).join(&skill).join("SKILL.md")).collect(),
        None => Vec::new(),
    };
    list.push(codebot_catalog::skills::home_skill_root(home).join(&skill).join("SKILL.md"));
    list.push(home.join(".claude").join("skills").join(&skill).join("SKILL.md"));
    list
}

/// `listHomeSkills()`: `[{slug, description, directory, file}]`.
pub fn home_skills(home: &Path) -> Value {
    let skills = list_home_skills(home).into_iter().map(|skill| {
        json!({
            "slug": skill.slug,
            "description": skill.description,
            "directory": skill.directory.display().to_string(),
            "file": skill.file.display().to_string(),
        })
    });
    Value::Array(skills.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skills_of_the_home_folder() {
        let home = tempfile::tempdir().expect("a temp folder");
        let folder = home.path().join(".agents").join("skills").join("notes");
        std::fs::create_dir_all(&folder).expect("the skill folder");
        std::fs::write(folder.join("SKILL.md"), "---\nname: notes\ndescription: Take notes.\n---\nBody\n").expect("the skill");
        let skills = home_skills(home.path());
        assert_eq!(skills.as_array().map(Vec::len), Some(1), "{skills}");
        assert_eq!(skills[0]["slug"], "notes");
        assert_eq!(home_skills(&home.path().join("none")), json!([]));
    }
}
