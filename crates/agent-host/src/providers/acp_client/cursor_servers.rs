//! `cursor-mcp-disabled.ts`: Cursor keeps a list of the MCP servers that are off in each project. With CodeBot's own servers
//! on that list, the agent would open without CodeBot's tools.
use crate::providers::confinement::Env;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// `enableCursorMcpServers(cwd, names)`.
pub(super) fn enable(env: &Env<'_>, cwd: &str, names: &[String]) -> Result<(), String> {
    let data = env
        .var("CURSOR_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".cursor")))
        .unwrap_or_default();
    let file = data.join("projects").join(project_slug(&project_root(Path::new(cwd)))).join("mcp-disabled.json");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let Value::Array(disabled) = serde_json::from_str(&text).map_err(|error| error.to_string())? else { return Ok(()) };
    let count = disabled.len();
    let kept: Vec<Value> =
        disabled.into_iter().filter(|name| !name.as_str().is_some_and(|name| names.iter().any(|own| own == name))).collect();
    if kept.len() == count {
        return Ok(());
    }
    let text = serde_json::to_string_pretty(&kept).map_err(|error| error.to_string())?;
    std::fs::write(&file, text).map_err(|error| error.to_string())
}

/// `cursorProjectRoot(cwd)`: the nearest folder with `.git`, else the folder itself.
fn project_root(cwd: &Path) -> PathBuf {
    let start = std::path::absolute(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let repository = start
        .ancestors()
        .take_while(|folder| *folder == start || folder.parent().is_some())
        .find(|folder| folder.join(".git").exists())
        .map(Path::to_path_buf);
    repository.unwrap_or(start)
}

/// `cursorProjectSlug(path)`.
fn project_slug(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.split(|letter: char| !letter.is_ascii_alphanumeric()).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_servers_of_codebot_leave_the_list_of_cursor_and_the_others_stay() {
        let folder = tempfile::tempdir().unwrap();
        let repository = folder.path().join("My repo");
        let work = repository.join("a").join("b");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(repository.join(".git")).unwrap();
        let data = folder.path().join("data");
        let list = data.join("projects").join(project_slug(&repository)).join("mcp-disabled.json");
        std::fs::create_dir_all(list.parent().unwrap()).unwrap();
        std::fs::write(&list, r#"["codebot","docs","codebot_browser"]"#).unwrap();
        let env = [("CURSOR_DATA_DIR".to_string(), data.to_string_lossy().into_owned())];
        let own = ["codebot".to_string(), "codebot_browser".to_string()];

        assert_eq!(enable(&Env(&env), &work.to_string_lossy(), &own), Ok(()));
        assert_eq!(std::fs::read_to_string(&list).unwrap(), "[\n  \"docs\"\n]");
        assert_eq!(enable(&Env(&env), &folder.path().to_string_lossy(), &own), Ok(()), "a project without a list");

        std::fs::write(&list, "not a list").unwrap();
        assert!(enable(&Env(&env), &work.to_string_lossy(), &own).is_err());
        assert_eq!(project_slug(Path::new("/Users/me/My  repo.app/")), "Users-me-My-repo-app");
    }
}
