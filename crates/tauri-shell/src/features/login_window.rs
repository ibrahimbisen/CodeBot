use serde_json::Value;
#[cfg(not(target_os = "macos"))]
use serde_json::json;
#[cfg(not(target_os = "macos"))]
use tauri::AppHandle;

pub const GET_CHANNEL: &str = "host:get-login-window-access";
pub const SET_CHANNEL: &str = "host:set-login-window-access";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    On,
    Off,
    Permissions,
}

pub fn parse_set_input(input: &Value) -> Result<Action, String> {
    match input.get("action").and_then(Value::as_str) {
        Some("on") => Ok(Action::On),
        Some("off") => Ok(Action::Off),
        Some("permissions") => Ok(Action::Permissions),
        _ => Err("Invalid change of the access before sign-in.".to_string()),
    }
}

#[cfg(not(target_os = "macos"))]
fn unsupported() -> Value {
    json!({ "state": "unsupported", "screenRecording": null, "accessibility": null, "fileVault": false })
}

#[cfg(not(target_os = "macos"))]
pub async fn get(_app: &AppHandle) -> Result<Value, String> {
    Ok(unsupported())
}

#[cfg(not(target_os = "macos"))]
pub async fn set(_app: &AppHandle, _action: Action) -> Result<Value, String> {
    Err("This computer does not have this setting.".to_string())
}

#[cfg(target_os = "macos")]
pub use mac::{get, set};

#[cfg(target_os = "macos")]
mod mac {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use codebot_login_window as helper;
    use codebot_preboot_host::{PROVISION_VERSION, Provision};
    use serde_json::{Value, json};
    use tauri::{AppHandle, Manager};

    use super::Action;

    const PROMPT: &str = "CodeBot wants to change the access to this Mac before sign-in.";
    const CHECK_PATIENCE: Duration = Duration::from_secs(10);

    fn app_bundle() -> Option<PathBuf> {
        let program = std::env::current_exe().ok()?.canonicalize().ok()?;
        let contents = program.parent()?.parent()?;
        let carries = contents.join(helper::IN_APP_BUNDLE).is_dir() && contents.join(helper::IN_APP_SIGNATURE).is_file();
        carries.then(|| contents.parent().map(Path::to_path_buf)).flatten()
    }

    fn version_of(bundle: &Path) -> Option<String> {
        let plist = std::fs::read_to_string(bundle.join("Contents/Info.plist")).ok()?;
        helper::plist_string(&plist, "CFBundleShortVersionString")
    }

    pub(super) fn state(layout: &helper::Layout, app: Option<&Path>, private_network: bool) -> &'static str {
        if !layout.installed() {
            return if app.is_some() { "off" } else { "unsupported" };
        }
        let Some(app) = app else { return "on" };
        let older = version_of(&app.join("Contents").join(helper::IN_APP_BUNDLE))
            .zip(version_of(&layout.helper))
            .is_some_and(|(bundled, installed)| helper::newer(&bundled, &installed));
        let refused = layout.read_status().is_some_and(|status| status.link == "refused");
        let changed = layout
            .read_public()
            .is_none_or(|installed| Path::new(&installed.app) != app || installed.private_network != private_network);
        if older || refused || changed { "update" } else { "on" }
    }

    fn permissions(bundle: &Path) -> Option<(bool, bool)> {
        let folder = private_folder().ok()?;
        let out = folder.join("permissions.json");
        let answer = || {
            let mut child = Command::new("/usr/bin/open")
                .args(["-n", "-g", "-W", "--stdout"])
                .arg(&out)
                .arg(bundle)
                .args(["--args", "permissions"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let started = Instant::now();
            while child.try_wait().ok()?.is_none() {
                if started.elapsed() > CHECK_PATIENCE {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let value: Value = serde_json::from_slice(&std::fs::read(&out).ok()?).ok()?;
            Some((value["screenRecording"].as_bool()?, value["accessibility"].as_bool()?))
        };
        let result = answer();
        let _ = std::fs::remove_dir_all(folder);
        result
    }

    fn private_folder() -> std::io::Result<PathBuf> {
        let folder = std::env::temp_dir().join(format!("codebot-login-window-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new().mode(0o700).create(&folder)?;
        Ok(folder)
    }

    fn status(layout: &helper::Layout, private_network: bool) -> Value {
        let app = app_bundle();
        let state = state(layout, app.as_deref(), private_network);
        let allowed = match state {
            "on" | "update" => permissions(&layout.helper),
            _ => None,
        };
        let file_vault = Command::new("/usr/bin/fdesetup")
            .arg("isactive")
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|output| output.stdout.starts_with(b"true"));
        json!({
            "state": state,
            "screenRecording": allowed.map(|allowed| allowed.0),
            "accessibility": allowed.map(|allowed| allowed.1),
            "fileVault": file_vault,
        })
    }

    async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
        tauri::async_runtime::spawn_blocking(work).await.map_err(|error| error.to_string())
    }

    pub async fn get(app: &AppHandle) -> Result<Value, String> {
        let private_network = app
            .try_state::<Arc<crate::core::Core>>()
            .and_then(|core| core.context().map(codebot_core::channels::host::private_network_only))
            .unwrap_or_default();
        blocking(move || status(&helper::Layout::system(), private_network)).await
    }

    fn as_root(script: &str) -> Result<bool, String> {
        let mut child = Command::new("/usr/bin/osascript")
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| error.to_string())?;
        let source = helper::admin_applescript(script, PROMPT);
        child.stdin.take().ok_or("No input.")?.write_all(source.as_bytes()).map_err(|error| error.to_string())?;
        let output = child.wait_with_output().map_err(|error| error.to_string())?;
        if output.status.success() {
            return Ok(true);
        }
        let error = String::from_utf8_lossy(&output.stderr);
        if error.contains("-128") {
            return Ok(false);
        }
        if error.trim_end().ends_with(&format!("({})", helper::EXIT_SIGNATURE)) {
            return Err("This build of CodeBot does not have a signed helper.".to_string());
        }
        Err("macOS did not make the change.".to_string())
    }

    fn install(app: &Path, provision: &Provision, public_key: String) -> Result<bool, String> {
        let layout = helper::Layout::system();
        let bytes = serde_json::to_vec(provision).map_err(|error| error.to_string())?;
        let folder = private_folder().map_err(|error| error.to_string())?;
        let file = folder.join("provision.json");
        let result = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|error| error.to_string())
            .and_then(|()| {
                let installed = helper::Installed {
                    app: app.to_string_lossy().into_owned(),
                    host_id: provision.host_id.clone(),
                    key: public_key,
                    private_network: provision.private_network,
                };
                let script = helper::install_script(
                    &layout,
                    &helper::Install {
                        app,
                        provision: &file,
                        provision_bytes: &bytes,
                        installed: &installed,
                        requirement: helper::REQUIREMENT,
                    },
                );
                as_root(&script)
            });
        let _ = std::fs::remove_dir_all(folder);
        result
    }

    pub async fn set(app: &AppHandle, action: Action) -> Result<Value, String> {
        match action {
            Action::On => {
                let bundle = app_bundle().ok_or("This build of CodeBot cannot set up the access before sign-in.")?;
                let core = app.try_state::<Arc<crate::core::Core>>().ok_or("The app is not ready.")?;
                let context = core.context().ok_or("The app is not ready.")?;
                let seed = codebot_core::channels::host::login_window_seed(context).await?;
                let provision = Provision {
                    version: PROVISION_VERSION,
                    account_url: seed.account_url,
                    host_id: seed.host_id,
                    machine_token: seed.machine_token,
                    private_network: seed.private_network,
                    team: seed.team,
                };
                provision.check()?;
                let public_key = seed.public_key;
                blocking(move || {
                    if install(&bundle, &provision, public_key)? {
                        if let Some(login_item) = crate::features::login_item::create(true, "production")
                            && let Err(error) = login_item.write(true)
                        {
                            tracing::warn!("login window: open at login not turned on: {error}");
                        }
                        ask(&helper::Layout::system().helper);
                    }
                    Ok::<_, String>(())
                })
                .await??;
            }
            Action::Off => {
                let removed = blocking(|| as_root(&helper::remove_script(&helper::Layout::system()))).await??;
                if removed
                    && let Some(core) = app.try_state::<Arc<crate::core::Core>>()
                    && let Some(context) = core.context()
                {
                    codebot_core::channels::host::renew_host_credential(context).await;
                }
            }
            Action::Permissions => {
                blocking(|| ask(&helper::Layout::system().helper)).await?;
            }
        }
        get(app).await
    }

    fn ask(bundle: &Path) {
        let _ = Command::new("/usr/bin/open")
            .args(["-n", "-g"])
            .arg(bundle)
            .args(["--args", "ask-permissions"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_state_follows_the_files() {
            let folder = tempfile::tempdir().expect("folder");
            let layout = helper::Layout {
                helper: folder.path().join("helper.app"),
                agent: folder.path().join("agent.plist"),
                data: folder.path().join("data"),
            };
            let app = folder.path().join("CodeBot.app");
            assert_eq!(state(&layout, None, false), "unsupported");
            assert_eq!(state(&layout, Some(&app), false), "off");

            let plist = |bundle: &Path, version: &str| {
                std::fs::create_dir_all(bundle.join("Contents/MacOS")).expect("bundle");
                let text = format!("<key>CFBundleShortVersionString</key><string>{version}</string>");
                std::fs::write(bundle.join("Contents/Info.plist"), text).expect("plist");
            };
            plist(&layout.helper, "1.0.1");
            plist(&app.join("Contents").join(helper::IN_APP_BUNDLE), "1.0.1");
            std::fs::write(layout.program(), "x").expect("program");
            std::fs::write(&layout.agent, "x").expect("agent");
            std::fs::create_dir_all(&layout.data).expect("data");
            let public = |app: &Path| {
                let installed = helper::Installed {
                    app: app.to_string_lossy().into_owned(),
                    host_id: "h".into(),
                    key: "k".into(),
                    private_network: false,
                };
                std::fs::write(layout.public(), serde_json::to_vec(&installed).expect("json")).expect("public");
            };
            public(&app);
            assert_eq!(state(&layout, Some(&app), false), "on");
            assert_eq!(state(&layout, Some(&app), true), "update");
            plist(&app.join("Contents").join(helper::IN_APP_BUNDLE), "1.0.2");
            assert_eq!(state(&layout, Some(&app), false), "update");
            plist(&app.join("Contents").join(helper::IN_APP_BUNDLE), "1.0.1");
            public(&folder.path().join("Elsewhere.app"));
            assert_eq!(state(&layout, Some(&app), false), "update");
        }

        #[test]
        fn only_the_three_changes_are_known() {
            assert_eq!(super::super::parse_set_input(&json!({ "action": "on" })), Ok(Action::On));
            assert!(super::super::parse_set_input(&json!({ "action": "run" })).is_err());
        }
    }
}
