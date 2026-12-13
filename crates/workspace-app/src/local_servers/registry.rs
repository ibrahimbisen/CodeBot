//! `LocalServerRegistry` (`src/main/local-servers/local-server-registry.ts`): the file `codebot-local-servers-v1.json`
//! with the servers on this computer and the hosts deleted here that the account still lists. Writes go one at a time
//! and replace the file atomically (`writeJsonFileAtomically`); a file of a newer version makes the list read-only.
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use tokio::sync::Mutex;

pub const LOCAL_SERVERS_FILE: &str = "codebot-local-servers-v1.json";

/// `error.remote.localServersReadOnly`.
pub const TEXT_READ_ONLY: &str =
    "This version of CodeBot cannot read the list of servers on this computer. Update CodeBot.";

/// `error.remote.localServerLimit` with `{limit}`.
pub fn text_limit(limit: usize) -> String {
    format!("You can have at most {limit} servers on this computer. Delete one to create another.")
}

/// `StoredLocalServer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLocalServer {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub encrypted_secret: String,
    pub server_id: Option<String>,
    pub fingerprint: Option<String>,
    pub public_key: Option<String>,
}

impl StoredLocalServer {
    /// The object as the schema gives it (its keys in the schema's order).
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "createdAt": self.created_at,
            "encryptedSecret": self.encrypted_secret,
            "serverId": self.server_id,
            "fingerprint": self.fingerprint,
            "publicKey": self.public_key,
        })
    }

    /// `storedLocalServerSchema` at `at` (the path of the server in the file): the first issue as Effect Schema
    /// words it.
    fn decode(value: &Value, at: &str) -> Result<Self, String> {
        let object = value.as_object().ok_or_else(|| issue("Expected object", at))?;
        let field = |name: &str| object.get(name).ok_or_else(|| issue("Missing key", &format!("{at}[\"{name}\"]")));
        let text = |name: &str| {
            field(name)?
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| issue("Expected string", &format!("{at}[\"{name}\"]")))
        };
        let nullable = |name: &str| match field(name)? {
            Value::Null => Ok(None),
            Value::String(text) => Ok(Some(text.clone())),
            _ => Err(issue("Expected string | null", &format!("{at}[\"{name}\"]"))),
        };
        let id = text("id")?;
        if !is_folder_id(&id) {
            return Err(issue(
                "Expected a string matching the RegExp ^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
                &format!("{at}[\"id\"]"),
            ));
        }
        Ok(Self {
            id,
            name: text("name")?,
            created_at: text("createdAt")?,
            encrypted_secret: text("encryptedSecret")?,
            server_id: nullable("serverId")?,
            fingerprint: nullable("fingerprint")?,
            public_key: nullable("publicKey")?,
        })
    }
}

/// An Effect Schema issue message: the words, then `\n  at <path>` when the issue is inside the value.
fn issue(message: &str, at: &str) -> String {
    if at.is_empty() { message.to_owned() } else { format!("{message}\n  at {at}") }
}

/// `folderId`: `^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$`.
pub fn is_folder_id(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, length)| {
            group.len() == length && group.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

/// A change of one server (`Partial<Omit<StoredLocalServer, "id">>` as `LocalServers` uses it: the identity).
#[derive(Debug, Clone, Default)]
pub struct IdentityChange {
    pub server_id: String,
    pub fingerprint: String,
    pub public_key: String,
}

#[derive(Default)]
struct State {
    servers: Vec<StoredLocalServer>,
    removed_host_ids: Vec<String>,
    read_only: bool,
}

pub struct LocalServerRegistry {
    path: PathBuf,
    state: std::sync::Mutex<State>,
    /// `#writes`: one write at a time.
    writes: Mutex<()>,
}

/// `isEmptyStoredFile`: nothing but NUL bytes and white space.
pub fn is_empty_stored_file(contents: &str) -> bool {
    codebot_team::js::js_trim(&contents.replace('\0', "")).is_empty()
}

/// `error.storage.unreadableFile`.
pub fn text_unreadable(path: &Path) -> String {
    format!("CodeBot cannot read {}. The file is damaged.", path.display())
}

fn decode_file(path: &Path, contents: &str) -> Result<(Vec<StoredLocalServer>, Vec<String>), String> {
    let text = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let value: Value = serde_json::from_str(text).map_err(|_| text_unreadable(path))?;
    let object = value.as_object().ok_or_else(|| issue("Expected object", ""))?;
    match object.get("version") {
        None => return Err(issue("Missing key", "[\"version\"]")),
        Some(version) if version.as_f64() != Some(1.0) => return Err(issue("Expected 1", "[\"version\"]")),
        Some(_) => {}
    }
    let servers = object
        .get("servers")
        .ok_or_else(|| issue("Missing key", "[\"servers\"]"))?
        .as_array()
        .ok_or_else(|| issue("Expected array", "[\"servers\"]"))?
        .iter()
        .enumerate()
        .map(|(index, server)| StoredLocalServer::decode(server, &format!("[\"servers\"][{index}]")))
        .collect::<Result<Vec<_>, _>>()?;
    let removed = match object.get("removedHostIds") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| issue("Expected string", &format!("[\"removedHostIds\"][{index}]")))
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(issue("Expected array | undefined", "[\"removedHostIds\"]")),
    };
    Ok((servers, removed))
}

/// `${path}.corrupt-${Date.now()}`: the damaged file is kept beside the new one.
pub fn set_aside_damaged_file(path: &Path) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".corrupt-{now}"));
    let _ = std::fs::rename(path, aside);
}

/// `writeJsonFileAtomically(path, value, { createDirectory: true })`: `JSON.stringify(value)` and a newline into a
/// temporary file (mode 0600, flushed), renamed over the file.
pub fn write_json_file_atomically(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        create_private_dir(folder)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let temporary = PathBuf::from(temporary);
    let content = format!("{}\n", codebot_team::js::stringify(value));
    let written = (|| {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temporary)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// `mkdir(path, { recursive: true, mode: 0o700 })`.
pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

impl LocalServerRegistry {
    pub fn new(path: PathBuf) -> Self {
        Self { path, state: std::sync::Mutex::new(State::default()), writes: Mutex::new(()) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn servers(&self) -> Vec<StoredLocalServer> {
        self.state().servers.clone()
    }

    pub fn removed_host_ids(&self) -> Vec<String> {
        self.state().removed_host_ids.clone()
    }

    pub fn read_only(&self) -> bool {
        self.state().read_only
    }

    /// `load()`: a missing file is an empty list; an empty file is set aside; an unreadable or invalid file makes the
    /// list read-only and fails.
    pub fn load(&self) -> Result<(), String> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                self.state().read_only = true;
                return Err(error.to_string());
            }
        };
        let contents = String::from_utf8_lossy(&bytes);
        if is_empty_stored_file(&contents) {
            set_aside_damaged_file(&self.path);
            return Ok(());
        }
        match decode_file(&self.path, &contents) {
            Ok((servers, removed)) => {
                let mut state = self.state();
                state.servers = servers;
                state.removed_host_ids = removed;
                Ok(())
            }
            Err(error) => {
                self.state().read_only = true;
                Err(error)
            }
        }
    }

    pub fn find(&self, id: &str) -> Option<StoredLocalServer> {
        self.state().servers.iter().find(|server| server.id == id).cloned()
    }

    pub fn find_by_server_id(&self, server_id: &str) -> Option<StoredLocalServer> {
        self.state().servers.iter().find(|server| server.server_id.as_deref() == Some(server_id)).cloned()
    }

    pub async fn add(&self, server: StoredLocalServer, limit: usize) -> Result<(), String> {
        self.write(
            move |servers| {
                if servers.len() < limit {
                    let mut next = servers.to_vec();
                    next.push(server);
                    Ok(next)
                } else {
                    Err(text_limit(limit))
                }
            },
            |removed| removed.to_vec(),
        )
        .await
    }

    pub async fn update(&self, id: &str, change: IdentityChange) -> Result<(), String> {
        self.write(
            |servers| {
                Ok(servers
                    .iter()
                    .map(|server| {
                        if server.id != id {
                            return server.clone();
                        }
                        StoredLocalServer {
                            server_id: Some(change.server_id.clone()),
                            fingerprint: Some(change.fingerprint.clone()),
                            public_key: Some(change.public_key.clone()),
                            ..server.clone()
                        }
                    })
                    .collect())
            },
            |removed| removed.to_vec(),
        )
        .await
    }

    pub async fn remove(&self, id: &str, removed_host_id: Option<&str>) -> Result<(), String> {
        self.write(
            |servers| Ok(servers.iter().filter(|server| server.id != id).cloned().collect()),
            |removed| match removed_host_id {
                Some(host) if !removed.iter().any(|known| known == host) => {
                    let mut next = removed.to_vec();
                    next.push(host.to_owned());
                    next
                }
                _ => removed.to_vec(),
            },
        )
        .await
    }

    pub async fn forget_removed_host(&self, host_id: &str) -> Result<(), String> {
        self.write(
            |servers| Ok(servers.to_vec()),
            |removed| removed.iter().filter(|candidate| *candidate != host_id).cloned().collect(),
        )
        .await
    }

    async fn write(
        &self,
        change: impl FnOnce(&[StoredLocalServer]) -> Result<Vec<StoredLocalServer>, String>,
        change_removed: impl FnOnce(&[String]) -> Vec<String>,
    ) -> Result<(), String> {
        let _turn = self.writes.lock().await;
        let (servers, removed) = {
            let state = self.state();
            if state.read_only {
                return Err(TEXT_READ_ONLY.to_owned());
            }
            (change(&state.servers)?, change_removed(&state.removed_host_ids))
        };
        let mut file = Map::new();
        file.insert("version".to_owned(), json!(1));
        file.insert("servers".to_owned(), Value::Array(servers.iter().map(StoredLocalServer::to_json).collect()));
        if !removed.is_empty() {
            file.insert("removedHostIds".to_owned(), json!(removed));
        }
        // A small file: written in place of an `await` on the file system (the turn is held across it).
        write_json_file_atomically(&self.path, &Value::Object(file)).map_err(|error| error.to_string())?;
        let mut state = self.state();
        state.servers = servers;
        state.removed_host_ids = removed;
        Ok(())
    }
}
