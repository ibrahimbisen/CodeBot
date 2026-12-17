//! `prepareRegistryAgent` of `src/main/acp-registry-install.ts` and `runRegistryInstaller` of
//! `src/main/acp-registry-process.ts`: a registry agent made ready in its version folder (a binary download, an
//! `npm install` or a `uv tool install`), then checked like a custom agent.
use super::catalog::{ARCHIVE_LIMIT, download};
use super::service::{Prepared, create_private_dir, write_private};
use codebot_app_catalog::custom_agents::{check, command as agent_command};
use codebot_provider_admin::archive;
use codebot_provider_admin::http::HttpClient;
use codebot_provider_admin::texts::{text, text_with};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);
const STOP_GRACE: Duration = Duration::from_secs(2);

fn failure(key: &str) -> String {
    text(&format!("error.provider.{key}"))
}

fn archive_invalid() -> String {
    failure("nativeArchiveInvalid")
}

/// `registryRelativePath(value)`: a path inside the payload folder, written with `/`.
pub fn registry_relative_path(value: &str) -> Result<String, String> {
    let path = value.strip_prefix("./").unwrap_or(value);
    let drive = path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && path.as_bytes().get(1) == Some(&b':');
    if path.is_empty()
        || Path::new(path).is_absolute()
        || path.starts_with('/')
        || drive
        || path.contains('\\')
        || path.contains('\0')
        || path.split('/').any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(archive_invalid());
    }
    Ok(path.to_owned())
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().map_or_else(Vec::new, |items| items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect())
}

fn env_pairs(value: &Value) -> Vec<(String, String)> {
    value.as_object().map_or_else(Vec::new, |env| {
        env.iter().filter_map(|(name, value)| value.as_str().map(|value| (name.clone(), value.to_owned()))).collect()
    })
}

fn io(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// `process.kill(-pid, signal)` on Unix; the process tree on Windows. Errors are ignored.
fn stop_group(pid: u32, kill: bool) {
    #[cfg(unix)]
    let _ = std::process::Command::new("kill")
        .args([if kill { "-KILL" } else { "-TERM" }, "--", &format!("-{pid}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    #[cfg(windows)]
    {
        let _ = kill;
        let _ = codebot_bridge::process::hide_console(&mut std::process::Command::new("taskkill"))
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// `runRegistryInstaller(executable, args, cwd, env)`: the installer in its own process group, five minutes at most;
/// a cancel or the time limit ends the group (`SIGTERM`, `SIGKILL` after two seconds).
pub async fn run_installer(
    executable: &str,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
    cancel: &CancellationToken,
) -> Result<(), String> {
    let (program, args, verbatim) = codebot_services::bw_cli::spawn_target(
        executable,
        args,
        cfg!(windows),
        std::env::var("ComSpec").ok().as_deref(),
    );
    let mut command = tokio::process::Command::new(program);
    #[cfg(windows)]
    if verbatim {
        for argument in &args {
            command.raw_arg(argument);
        }
    } else {
        command.args(&args);
    }
    #[cfg(not(windows))]
    {
        let _ = verbatim;
        command.args(&args);
    }
    command
        .current_dir(cwd)
        .envs(env.iter().map(|(name, value)| (name.as_str(), value.as_str())))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = command.spawn().map_err(|_| failure("registryInstallFailed"))?;
    let pid = child.id();
    let ended = tokio::select! {
        status = child.wait() => Some(status),
        () = tokio::time::sleep(INSTALL_TIMEOUT) => None,
        () = cancel.cancelled() => None,
    };
    if let Some(pid) = pid {
        stop_group(pid, false);
        if ended.is_none() && tokio::time::timeout(STOP_GRACE, child.wait()).await.is_err() {
            stop_group(pid, true);
            let _ = child.wait().await;
        }
        stop_group(pid, true);
    }
    match ended {
        Some(Ok(status)) if status.success() => Ok(()),
        _ if cancel.is_cancelled() => Err(failure("registryCancelled")),
        _ => Err(failure("registryInstallFailed")),
    }
}

/// `packageCommand(command, args, cwd, env)`: `npm` or `uv` from the login shell's `PATH`.
async fn package_command(
    command: &str,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
    cancel: &CancellationToken,
) -> Result<(), String> {
    let name = command.to_owned();
    let executable = tokio::task::spawn_blocking(move || agent_command::resolve_agent_command(&name))
        .await
        .map_err(io)?
        .map_err(|error| error.message)?;
    let Some(executable) = executable else {
        return Err(text_with("error.provider.registryPrerequisite", &[("tool", command.to_owned())]));
    };
    run_installer(&executable, args, cwd, env, cancel).await
}

/// `prepareRegistryAgent(agent, distribution, folder)`.
pub async fn prepare_registry_agent(
    client: &HttpClient,
    entry: &Value,
    distribution: &str,
    folder: &Path,
    target_name: &str,
    cancel: &CancellationToken,
) -> Result<Prepared, String> {
    let payload = folder.join("runtime");
    create_private_dir(&payload).map_err(io)?;
    let windows = cfg!(windows);
    let prepared = match distribution {
        "binary" => {
            let target = &entry["distribution"]["binary"][target_name];
            if !target.is_object() {
                return Err(failure("registryMissing"));
            }
            let command_path = registry_relative_path(target["cmd"].as_str().unwrap_or_default())?;
            let address = target["archive"].as_str().unwrap_or_default();
            let bytes = tokio::select! {
                bytes = download(client, address, ARCHIVE_LIMIT) => bytes?,
                () = cancel.cancelled() => return Err(failure("registryCancelled")),
            };
            let archive_path = folder.join("download");
            write_private(&archive_path, &bytes).map_err(io)?;
            if let Some(expected) = target["sha256"].as_str() {
                let actual = codebot_provider_admin::files::sha256_file(&archive_path).map_err(|failure| failure.message)?;
                if actual != expected.to_ascii_lowercase() {
                    return Err(failure("nativeChecksum"));
                }
            }
            let pathname = url::Url::parse(address).map(|url| url.path().to_owned()).unwrap_or_default();
            if pathname.ends_with(".zip") {
                archive::extract_zip_tree(&archive_path, &payload, &[""], &archive_invalid())
                    .await
                    .map_err(|failure| failure.message)?;
            } else if pathname.ends_with(".tar.gz") || pathname.ends_with(".tgz") {
                let listing = archive::exec_file(
                    &archive::tar_executable(),
                    &["-tzf".to_owned(), archive_path.to_string_lossy().into_owned()],
                    &[],
                    16 * 1024 * 1024,
                )
                .await
                .map_err(|failure| failure.message)?;
                let roots: Vec<String> = listing
                    .stdout
                    .split('\n')
                    .map(|line| line.strip_suffix('\r').unwrap_or(line))
                    .filter(|line| !line.is_empty())
                    .map(|name| archive::archive_entry_name(name).split('/').next().unwrap_or_default().to_owned())
                    .collect();
                let roots: Vec<&str> = roots.iter().map(String::as_str).collect();
                archive::assert_safe_archive(&archive_path, &roots, &archive_invalid(), false)
                    .await
                    .map_err(|failure| failure.message)?;
                archive::extract_archive(&archive_path, &payload).await.map_err(|failure| failure.message)?;
            } else {
                let command = payload.join(&command_path);
                if let Some(parent) = command.parent() {
                    std::fs::create_dir_all(parent).map_err(io)?;
                }
                std::fs::copy(&archive_path, &command).map_err(io)?;
            }
            archive::reject_non_regular_files(&payload, false).await.map_err(|failure| failure.message)?;
            let prepared = Prepared {
                command: payload.join(&command_path).to_string_lossy().into_owned(),
                args: strings(&target["args"]),
                env: env_pairs(&target["env"]),
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&prepared.command, std::fs::Permissions::from_mode(0o755)).map_err(io)?;
            }
            prepared
        }
        "npx" => {
            let target = &entry["distribution"]["npx"];
            if !target.is_object() {
                return Err(failure("registryMissing"));
            }
            let package = target["package"].as_str().unwrap_or_default();
            let args: Vec<String> = ["install", "--prefix", &payload.to_string_lossy(), "--omit=dev", "--no-audit", "--no-fund", "--save-exact", package]
                .into_iter()
                .map(str::to_owned)
                .collect();
            package_command("npm", &args, folder, &[], cancel).await?;
            let name = &package[..package.rfind('@').unwrap_or(0)];
            let manifest: Value = std::fs::read_to_string(payload.join("node_modules").join(name).join("package.json"))
                .map_err(io)
                .and_then(|text| serde_json::from_str(&text).map_err(io))?;
            let base = name.rsplit('/').next().unwrap_or(name).to_owned();
            let bins: Vec<(String, String)> = match &manifest["bin"] {
                Value::String(bin) => vec![(base.clone(), bin.clone())],
                Value::Object(bins) => {
                    bins.iter().filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.to_owned()))).collect()
                }
                _ => Vec::new(),
            };
            let selected = bins.iter().find(|(key, _)| *key == base).or(if bins.len() == 1 { bins.first() } else { None });
            let Some((bin_name, bin_path)) = selected else { return Err(archive_invalid()) };
            registry_relative_path(bin_path)?;
            let bin_name = registry_relative_path(bin_name)?;
            if bin_name.contains('/') {
                return Err(archive_invalid());
            }
            Prepared {
                command: payload
                    .join("node_modules")
                    .join(".bin")
                    .join(format!("{bin_name}{}", if windows { ".cmd" } else { "" }))
                    .to_string_lossy()
                    .into_owned(),
                args: strings(&target["args"]),
                env: env_pairs(&target["env"]),
            }
        }
        _ => {
            let target = &entry["distribution"]["uvx"];
            if !target.is_object() {
                return Err(failure("registryMissing"));
            }
            let package = target["package"].as_str().unwrap_or_default();
            let bin_directory = payload.join("bin");
            let env = vec![
                ("UV_TOOL_DIR".to_owned(), payload.join("tools").to_string_lossy().into_owned()),
                ("UV_TOOL_BIN_DIR".to_owned(), bin_directory.to_string_lossy().into_owned()),
            ];
            let args: Vec<String> =
                vec!["tool".into(), "install".into(), "--no-progress".into(), "--no-managed-python".into(), uv_requirement(package)];
            package_command("uv", &args, folder, &env, cancel).await?;
            let mut names: Vec<String> = std::fs::read_dir(&bin_directory)
                .map_err(io)?
                .filter_map(|entry| entry.ok().map(|entry| entry.file_name().to_string_lossy().into_owned()))
                .collect();
            names.sort();
            let package_name = package.split(['@', '=']).next().unwrap_or_default();
            let wanted = format!("{package_name}{}", if windows { ".exe" } else { "" });
            let name = if names.contains(&wanted) {
                wanted
            } else if names.len() == 1 {
                names.remove(0)
            } else {
                return Err(archive_invalid());
            };
            Prepared { command: bin_directory.join(name).to_string_lossy().into_owned(), args: strings(&target["args"]), env: env_pairs(&target["env"]) }
        }
    };
    let executable = std::fs::canonicalize(&prepared.command).map_err(io)?;
    let payload_real = std::fs::canonicalize(&payload).map_err(io)?;
    if !executable.starts_with(&payload_real) || !executable.is_file() {
        return Err(archive_invalid());
    }
    codebot_services::custom_agents::assert_agent_args(&prepared.args).map_err(|error| error.message)?;
    codebot_services::custom_agents::assert_windows_script_args(&prepared.command, &prepared.args, agent_command::node_platform())
        .map_err(|error| error.message)?;
    check::check_acp_agent(check::CheckTarget {
        executable: prepared.command.clone(),
        args: prepared.args.clone(),
        env: prepared.env.clone(),
        path: None,
        timeout: check::CHECK_TIMEOUT,
        list_models: false,
    })
    .await
    .map_err(|error| error.message)?;
    Ok(prepared)
}

/// `target.package.replace(/@(?=v?\d)/u, "==")`: the first `@` before a version becomes `==`.
pub fn uv_requirement(package: &str) -> String {
    let bytes = package.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'@' {
            continue;
        }
        let rest = &bytes[index + 1..];
        let digit = match rest.first() {
            Some(b'v') => rest.get(1).is_some_and(u8::is_ascii_digit),
            Some(first) => first.is_ascii_digit(),
            None => false,
        };
        if digit {
            return format!("{}=={}", &package[..index], &package[index + 1..]);
        }
    }
    package.to_owned()
}

/// The prepare of the app.
pub fn app_prepare(client: HttpClient, target: String) -> super::service::Prepare {
    std::sync::Arc::new(move |entry, distribution, folder: PathBuf, cancel| {
        let (client, target) = (client.clone(), target.clone());
        Box::pin(async move { prepare_registry_agent(&client, &entry, &distribution, &folder, &target, &cancel).await })
    })
}

#[cfg(all(test, windows))]
mod tests {
    /// npm on Windows is `npm.cmd`, most often in a folder with a space in its name.
    #[tokio::test]
    async fn the_installer_can_be_a_command_file() {
        let folder = tempfile::tempdir().unwrap();
        let programs = folder.path().join("Program Files");
        std::fs::create_dir(&programs).unwrap();
        let npm = programs.join("npm.cmd");
        std::fs::write(&npm, "@echo off\r\n>\"out.txt\" echo %~1,%~2\r\n").unwrap();
        let args = ["install".to_string(), "@scope/agent@1.2.0".to_string()];
        super::run_installer(&npm.display().to_string(), &args, folder.path(), &[], &Default::default()).await.unwrap();
        let out = std::fs::read_to_string(folder.path().join("out.txt")).unwrap();
        assert_eq!(out.trim(), "install,@scope/agent@1.2.0");
    }
}
