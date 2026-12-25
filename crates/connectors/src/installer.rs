use crate::error::ConnError;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub fn aborted() -> ConnError {
    ConnError::named("AbortError", "This operation was aborted")
}

pub fn random_hex(len: usize) -> String {
    (0..len).map(|_| format!("{:02x}", rand::random::<u8>())).collect()
}

pub fn staging_id() -> String {
    random_hex(6)
}

pub fn download_archive(url: &str, archive: &Path, failed: &str, cancel: &CancellationToken) -> Result<String, ConnError> {
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).tls_config(codebot_tls::for_ureq()).proxy(None).timeout_global(Some(DOWNLOAD_TIMEOUT)).build().into();
    if cancel.is_cancelled() {
        return Err(aborted());
    }
    let response = agent.get(url).call().map_err(|_| ConnError::new("fetch failed"))?;
    if !response.status().is_success() {
        return Err(ConnError::new(failed));
    }
    let declared = response.headers().get("content-length").and_then(|value| value.to_str().ok()).and_then(|value| value.trim().parse::<f64>().ok()).unwrap_or(0.0);
    if declared > MAX_ARCHIVE_BYTES as f64 {
        return Err(ConnError::new(failed));
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(archive).map_err(|error| ConnError::io(&error, "open", Some(archive)))?;
    let mut hash = Sha256::new();
    let mut body = response.into_body().into_with_config().limit(MAX_ARCHIVE_BYTES + 1).reader();
    let mut size: u64 = 0;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(aborted());
        }
        let read = body.read(&mut chunk).map_err(|error| ConnError::new(error.to_string()))?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > MAX_ARCHIVE_BYTES {
            return Err(ConnError::new(failed));
        }
        hash.update(&chunk[..read]);
        file.write_all(&chunk[..read]).map_err(|error| ConnError::io(&error, "write", None))?;
    }
    Ok(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn file_sha256(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        hash.update(&chunk[..read]);
    }
    Some(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

fn io_error(error: std::io::Error, syscall: &str, path: &Path) -> ConnError {
    ConnError::io(&error, syscall, Some(path))
}

pub fn make_executable(path: &Path) -> Result<(), ConnError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).map_err(|error| io_error(error, "chmod", path))?;
    }
    let _ = path;
    Ok(())
}

pub fn replace_directory(staging: &Path, destination: &Path) -> Result<(), ConnError> {
    crate::files::remove_forced(destination)?;
    std::fs::rename(staging, destination).map_err(|error| io_error(error, "rename", staging))
}

pub fn extract_zip(archive: &Path, destination: &Path, names: &[&str], failed: &str) -> Result<(), ConnError> {
    codebot_services::bw_cli::extract_zip_files(archive, destination, names, failed).map_err(|error| ConnError::new(error.message))
}

pub struct OnePasswordRelease {
    pub version: &'static str,
    pub url: String,
    pub sha256: String,
    pub executable: &'static str,
}

pub const ONEPASSWORD_CLI_VERSION: &str = "2.39.0";

pub fn onepassword_release(target: &str) -> Option<OnePasswordRelease> {
    let (name, sha256) = match target {
        "darwin-arm64" => ("op_darwin_arm64", "05391d3388a0c0b4f602691bedc1ab368541c487b6f14d2e3399743b4682af67"),
        "darwin-x64" => ("op_darwin_amd64", "753fbf56b00996426edbb8439d2f3c0be9227b9557cdff468fb144cd3621aa6e"),
        "linux-x64" => ("op_linux_amd64", "6fba7f376b6c6dec49f41b06408930a43ad064cce103c6a2ce5b3d0413a86434"),
        "linux-arm64" => ("op_linux_arm64", "829baeff1c07e055cfa132031b1d9f2282ccdf5076258e482caf2fda70aea5d0"),
        "win32-x64" => ("op_windows_amd64", "38b3748d76d104469eb6e2744f843d2a7e03d1b6d330cc42d600cff379c37bab"),
        _ => return None,
    };
    Some(OnePasswordRelease {
        version: ONEPASSWORD_CLI_VERSION,
        url: format!("https://cache.agilebits.com/dist/1P/op2/pkg/v{ONEPASSWORD_CLI_VERSION}/{name}_v{ONEPASSWORD_CLI_VERSION}.zip"),
        sha256: sha256.to_owned(),
        executable: if target == "win32-x64" { "op.exe" } else { "op" },
    })
}

pub fn onepassword_cli_path(directory: &Path, release: &OnePasswordRelease) -> PathBuf {
    directory.join(release.version).join(release.executable)
}

pub fn install_onepassword_cli(directory: &Path, release: &OnePasswordRelease, cancel: &CancellationToken) -> Result<PathBuf, ConnError> {
    let failed = crate::text::text("error.connector.onePasswordCliInstallFailed");
    let destination = directory.join(release.version);
    let id = staging_id();
    let staging = directory.join(format!(".staging-{id}"));
    let archive = directory.join(format!(".staging-{id}.zip"));
    std::fs::create_dir_all(directory).map_err(|error| io_error(error, "mkdir", directory))?;
    let result = (|| {
        let digest = download_archive(&release.url, &archive, &failed, cancel)?;
        if digest != release.sha256 {
            return Err(ConnError::new(failed.clone()));
        }
        std::fs::create_dir(&staging).map_err(|error| io_error(error, "mkdir", &staging))?;
        let signature = format!("{}.sig", release.executable);
        extract_zip(&archive, &staging, &[release.executable, &signature], &failed)?;
        make_executable(&staging.join(release.executable))?;
        replace_directory(&staging, &destination)?;
        Ok(onepassword_cli_path(directory, release))
    })();
    let _ = std::fs::remove_file(&archive);
    let _ = crate::files::remove_forced(&staging);
    result
}

pub fn installed_onepassword_cli(directory: &Path, release: &OnePasswordRelease) -> Option<PathBuf> {
    let path = onepassword_cli_path(directory, release);
    std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file).map(|_| path)
}

pub struct ProtonRelease {
    pub version: &'static str,
    pub url: String,
    pub sha256: String,
    pub zipped: bool,
    pub executable: &'static str,
    pub installed: Vec<(&'static str, String)>,
}

pub const PROTON_PASS_CLI_VERSION: &str = "2.7.0";

pub fn proton_release(target: &str) -> Option<ProtonRelease> {
    let single = |name: &str, sha256: &str| (name.to_owned(), sha256.to_owned(), vec![("pass-cli", sha256.to_owned())]);
    let (name, sha256, installed) = match target {
        "darwin-arm64" => single("pass-cli-macos-aarch64", "f17222619b4c4c4112eccc3796edea4bc0e4a341dc8960f7bb4023782adcc4a1"),
        "darwin-x64" => single("pass-cli-macos-x86_64", "1829f7ecef108df5e14f92081cf4a4412c0fdc5be2034f9ee85d1e6745a62322"),
        "linux-arm64" => single("pass-cli-linux-aarch64", "93918d5621593cac88956854d0f52cbc43851dcd9c01840ffe48a88b3be84c6b"),
        "linux-x64" => single("pass-cli-linux-x86_64", "fd933e76179a5a33b295853e9c6696e49e584fe2141b1aafc63a3d78c0791cdb"),
        "win32-x64" => (
            "pass-cli-windows-x86_64.zip".to_owned(),
            "c752af109dbda98ad154dfcdb40e8e43f1a38bc37de224b6182647b625290bb7".to_owned(),
            vec![
                ("pass-cli.exe", "1a270d4a058e989ba481c4eb00cb541bb5f6fd2ea3bb81473de3f4061fd3ed77".to_owned()),
                ("libcrypto-3-x64.dll", "88b1760db84d724cf5bc40be5dcbcd0a835e42c3ed239e397a61f73acabbf4c8".to_owned()),
            ],
        ),
        _ => return None,
    };
    Some(ProtonRelease {
        version: PROTON_PASS_CLI_VERSION,
        zipped: name.ends_with(".zip"),
        url: format!("https://proton.me/download/pass-cli/{PROTON_PASS_CLI_VERSION}/{name}"),
        sha256,
        executable: if target == "win32-x64" { "pass-cli.exe" } else { "pass-cli" },
        installed,
    })
}

fn installed_files_match(destination: &Path, release: &ProtonRelease) -> bool {
    release.installed.iter().all(|(name, sha256)| file_sha256(&destination.join(name)).as_deref() == Some(sha256.as_str()))
}

pub fn install_proton_pass_cli(directory: &Path, release: &ProtonRelease, cancel: &CancellationToken) -> Result<PathBuf, ConnError> {
    let destination = directory.join(release.version);
    let path = destination.join(release.executable);
    if installed_files_match(&destination, release) {
        return Ok(path);
    }
    let failed = crate::text::text("error.connector.protonPassCliInstallFailed");
    let staging = directory.join(format!(".staging-{}", staging_id()));
    let download = PathBuf::from(format!("{}.download", staging.display()));
    std::fs::create_dir_all(directory).map_err(|error| io_error(error, "mkdir", directory))?;
    let result = (|| {
        let digest = download_archive(&release.url, &download, &failed, cancel)?;
        if digest != release.sha256 {
            return Err(ConnError::new(failed.clone()));
        }
        std::fs::create_dir(&staging).map_err(|error| io_error(error, "mkdir", &staging))?;
        if release.zipped {
            let names: Vec<&str> = release.installed.iter().map(|(name, _)| *name).collect();
            extract_zip(&download, &staging, &names, &failed)?;
        } else {
            std::fs::rename(&download, staging.join(release.executable)).map_err(|error| io_error(error, "rename", &download))?;
        }
        if !installed_files_match(&staging, release) {
            return Err(ConnError::new(failed.clone()));
        }
        make_executable(&staging.join(release.executable))?;
        replace_directory(&staging, &destination)?;
        Ok(path.clone())
    })();
    let _ = std::fs::remove_file(&download);
    let _ = crate::files::remove_forced(&staging);
    result
}
