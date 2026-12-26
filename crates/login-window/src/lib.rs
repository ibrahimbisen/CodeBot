//! What the app and the login window helper of macOS share. The helper (`codebot-login-window-helper`) is a
//! LaunchAgent that launchd starts, as root, in the login window session only. Nothing connects to it on this computer.
//!
//! Everything that runs as root or that root reads is in places that only root can change ([`Layout`]). The app, which
//! a normal user can replace, is only ever a source: the copy is made in a root-only folder first and checked there.
//!
//! - Install and remove: one shell script each ([`install_script`], [`remove_script`]) that the app runs with the
//!   administrator password window of macOS.
//! - Update: the helper takes a newer copy from the installed app only when [`update_signature_ok`] and `codesign` pass.

use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const LABEL: &str = "app.codebot.desktop.loginwindow";
/// The helper's bundle and program names.
pub const BUNDLE_NAME: &str = "CodeBotLoginWindow.app";
pub const PROGRAM: &str = "codebot-login-window";
/// Where the app carries the helper, below `Contents`.
pub const IN_APP_BUNDLE: &str = "Library/LaunchServices/CodeBotLoginWindow.app";
/// The release's update signature of the helper's program, below `Contents`.
pub const IN_APP_SIGNATURE: &str = "Resources/login-window.sig";

/// Only a program of this identifier that the release's Developer ID signed.
pub const REQUIREMENT: &str = "identifier \"app.codebot.desktop.loginwindow\" and anchor apple generic and certificate \
    1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and \
    certificate leaf[subject.OU] = \"PBF542K4U3\"";

/// The places of the helper.
#[derive(Debug, Clone)]
pub struct Layout {
    /// The helper's bundle.
    pub helper: PathBuf,
    /// The LaunchAgent.
    pub agent: PathBuf,
    /// The secrets and the state.
    pub data: PathBuf,
}

impl Layout {
    pub fn system() -> Self {
        Self {
            helper: PathBuf::from("/Library/PrivilegedHelperTools").join(format!("{LABEL}.app")),
            agent: PathBuf::from("/Library/LaunchAgents").join(format!("{LABEL}.plist")),
            data: PathBuf::from("/var/db/app.codebot.loginwindow"),
        }
    }

    pub fn program(&self) -> PathBuf {
        self.helper.join("Contents/MacOS").join(PROGRAM)
    }

    /// Root only: the computer's host credential and key.
    pub fn provision(&self) -> PathBuf {
        self.data.join("provision.json")
    }

    /// For everybody: [`Installed`].
    pub fn public(&self) -> PathBuf {
        self.data.join("public.json")
    }

    /// For everybody: [`Status`].
    pub fn status(&self) -> PathBuf {
        self.data.join("status.json")
    }

    pub fn installed(&self) -> bool {
        self.program().is_file() && self.agent.is_file()
    }

    pub fn read_public(&self) -> Option<Installed> {
        serde_json::from_slice(&std::fs::read(self.public()).ok()?).ok()
    }

    pub fn read_status(&self) -> Option<Status> {
        serde_json::from_slice(&std::fs::read(self.status()).ok()?).ok()
    }
}

/// What is set up, without secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Installed {
    /// The app that the helper takes its updates from.
    pub app: String,
    pub host_id: String,
    /// The fingerprint of the computer's public key at the setup: after a new key the setup is made again.
    pub key: String,
}

/// What the helper saw the last time it ran at the login window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Status {
    pub version: String,
    /// Seconds since 1970.
    pub at: u64,
    pub screen_recording: bool,
    pub accessibility: bool,
    /// `connected`, `lost`, `refused` or `waiting` (a CodeBot app runs, so the helper stays away).
    pub link: String,
}

fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.').map(|part| part.parse().ok());
    let all = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(all)
}

/// Whether `candidate` is a later version than `current`. An unknown text is never later.
pub fn newer(candidate: &str, current: &str) -> bool {
    matches!((numbers(candidate), numbers(current)), (Some(candidate), Some(current)) if candidate > current)
}

/// The update signature as the release makes it (`tauri signer sign`: both arguments are base64 of a minisign file).
pub fn update_signature_ok(program: &[u8], signature: &str, public_key: &str) -> bool {
    let text = |encoded: &str| {
        STANDARD
            .decode(encoded.trim())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    };
    let (Some(signature), Some(public_key)) = (text(signature), text(public_key)) else {
        return false;
    };
    let (Ok(key), Ok(signature)) = (
        minisign_verify::PublicKey::decode(&public_key),
        minisign_verify::Signature::decode(&signature),
    ) else {
        return false;
    };
    key.verify(program, &signature, true).is_ok()
}

/// Where the helper looks for a newer version of itself.
pub struct Update<'a> {
    pub layout: &'a Layout,
    /// [`REQUIREMENT`].
    pub requirement: &'a str,
    /// The public key of the release's updates; a build without it never updates itself.
    pub public_key: &'a str,
    /// The version of the running helper.
    pub current: &'a str,
}

impl Update<'_> {
    fn version_of(bundle: &Path) -> Option<String> {
        plist_string(
            &std::fs::read_to_string(bundle.join("Contents/Info.plist")).ok()?,
            "CFBundleShortVersionString",
        )
    }

    /// Takes the helper of the installed app when it is newer and genuine: the new version. The app can be replaced by
    /// a normal user, so every check is on a copy in a folder that only the helper's user (root) can change.
    pub fn take(&self) -> Result<Option<String>, String> {
        let Some(installed) = self.layout.read_public() else {
            return Ok(None);
        };
        let contents = Path::new(&installed.app).join("Contents");
        let candidate = contents.join(IN_APP_BUNDLE);
        if self.public_key.is_empty()
            || !Self::version_of(&candidate).is_some_and(|version| newer(&version, self.current))
        {
            return Ok(None);
        }
        let stage = self.layout.data.join("update");
        let _ = std::fs::remove_dir_all(&stage);
        std::fs::create_dir(&stage).map_err(|error| error.to_string())?;
        let result = self.take_staged(&contents, &candidate, &stage);
        let _ = std::fs::remove_dir_all(&stage);
        result.map(Some)
    }

    fn take_staged(
        &self,
        contents: &Path,
        candidate: &Path,
        stage: &Path,
    ) -> Result<String, String> {
        use std::os::unix::fs::PermissionsExt;
        let text = |error: std::io::Error| error.to_string();
        std::fs::set_permissions(stage, std::fs::Permissions::from_mode(0o700)).map_err(text)?;
        let staged = stage.join(BUNDLE_NAME);
        run(
            "/usr/bin/ditto",
            &[
                "--noqtn".as_ref(),
                "--noacl".as_ref(),
                candidate.as_os_str(),
                staged.as_os_str(),
            ],
        )?;
        run(
            "/bin/chmod",
            &[
                "-R".as_ref(),
                "u+rwX,go+rX,go-w".as_ref(),
                staged.as_os_str(),
            ],
        )?;
        let requirement = format!("={}", self.requirement);
        run(
            "/usr/bin/codesign",
            &[
                "--verify".as_ref(),
                "--strict".as_ref(),
                "--deep".as_ref(),
                "-R".as_ref(),
                requirement.as_ref(),
                staged.as_os_str(),
            ],
        )
        .map_err(|_| {
            "The new helper does not have the release's Developer ID signature.".to_string()
        })?;
        let program = std::fs::read(staged.join("Contents/MacOS").join(PROGRAM)).map_err(text)?;
        let signature = std::fs::read_to_string(contents.join(IN_APP_SIGNATURE)).map_err(text)?;
        if !update_signature_ok(&program, &signature, self.public_key) {
            return Err("The new helper does not have the release's update signature.".to_string());
        }
        let version = Self::version_of(&staged)
            .filter(|version| newer(version, self.current))
            .ok_or("The new helper is not newer.")?;
        let previous = stage.join("previous");
        std::fs::rename(&self.layout.helper, &previous).map_err(text)?;
        if let Err(error) = std::fs::rename(&staged, &self.layout.helper) {
            let _ = std::fs::rename(&previous, &self.layout.helper);
            return Err(text(error));
        }
        Ok(version)
    }
}

fn run(program: &str, arguments: &[&std::ffi::OsStr]) -> Result<(), String> {
    let status = std::process::Command::new(program)
        .args(arguments)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|error| format!("{program}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} ended with {status}."))
    }
}

/// The value of a key of an XML property list that the release wrote.
pub fn plist_string(plist: &str, key: &str) -> Option<String> {
    let after = plist
        .split_once(&format!("<key>{key}</key>"))?
        .1
        .trim_start();
    Some(
        after
            .strip_prefix("<string>")?
            .split_once("</string>")?
            .0
            .to_string(),
    )
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn agent_plist(layout: &Layout) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{program}</string>
    <string>serve</string>
  </array>
  <key>LimitLoadToSessionType</key>
  <string>LoginWindow</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>10</integer>
  <key>AssociatedBundleIdentifiers</key>
  <array>
    <string>app.codebot.desktop</string>
  </array>
</dict>
</plist>
"#,
        program = xml(&layout.program().to_string_lossy())
    )
}

/// One argument of `/bin/sh`.
fn quoted(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

fn text_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

const PREAMBLE: &str = "set -eu\nPATH=/usr/bin:/bin:/usr/sbin:/sbin\nexport PATH\numask 022\n";

/// What the install script takes from the user's side. Neither is trusted: the bundle is checked with `codesign` and
/// the setup file with its SHA-256, both on a copy in a folder that only root can change.
pub struct Install<'a> {
    /// The app bundle (`CodeBot.app`).
    pub app: &'a Path,
    /// A file with the setup (`codebot_preboot_host::Provision`), readable by this user only.
    pub provision: &'a Path,
    /// The content of that file, for its hash.
    pub provision_bytes: &'a [u8],
    pub installed: &'a Installed,
    /// [`REQUIREMENT`]; a test build has another signature.
    pub requirement: &'a str,
}

/// The exit codes of [`install_script`].
pub const EXIT_SIGNATURE: i32 = 11;
pub const EXIT_SETUP: i32 = 12;

/// A heredoc delimiter that no line of the content is.
fn heredoc(path: &Path, content: &str) -> String {
    format!(
        "cat > {} <<'CODEBOT_END_OF_FILE'\n{}\nCODEBOT_END_OF_FILE\n",
        quoted(path),
        content.trim_end()
    )
}

pub fn install_script(layout: &Layout, install: &Install<'_>) -> String {
    let data = quoted(&layout.data);
    let helper = quoted(&layout.helper);
    let agent = quoted(&layout.agent);
    let provision = quoted(&layout.provision());
    let source = quoted(&install.app.join("Contents").join(IN_APP_BUNDLE));
    let file = quoted(install.provision);
    let hash = format!("{:x}", Sha256::digest(install.provision_bytes));
    let requirement = text_quoted(&format!("={}", install.requirement));
    let public = serde_json::to_string(install.installed).unwrap_or_default();
    let parents = [&layout.helper, &layout.agent]
        .map(|path| path.parent().map(quoted).unwrap_or_default())
        .join(" ");
    let mut script = String::from(PREAMBLE);
    script.push_str(&format!(
        "[ ! -L {data} ] || exit 10\nmkdir -p {data} {parents}\nchmod 755 {data}\n\
         stage=$(mktemp -d {data}/stage.XXXXXX)\ntrap 'rm -rf \"$stage\"' EXIT\n\
         ditto --noqtn --noacl {source} \"$stage/helper.app\"\n\
         [ \"$(id -u)\" != 0 ] || chown -R root:wheel \"$stage/helper.app\"\n\
         chmod -R u+rwX,go+rX,go-w \"$stage/helper.app\"\n\
         codesign --verify --strict --deep -R {requirement} \"$stage/helper.app\" || exit {EXIT_SIGNATURE}\n\
         (umask 077; cat {file} > \"$stage/provision.json\")\n\
         [ \"$(shasum -a 256 < \"$stage/provision.json\" | cut -d' ' -f1)\" = {hash} ] || exit {EXIT_SETUP}\n\
         rm -rf {helper}\nmv \"$stage/helper.app\" {helper}\nmv -f \"$stage/provision.json\" {provision}\n\
         chmod 600 {provision}\nrm -f {status}\n",
        status = quoted(&layout.status()),
    ));
    script.push_str(&heredoc(&layout.public(), &public));
    script.push_str(&heredoc(&layout.agent, &agent_plist(layout)));
    script.push_str(&format!("chmod 644 {agent} {}\n", quoted(&layout.public())));
    script
}

/// Removes the LaunchAgent, the running helper, its program, the secrets and the state.
pub fn remove_script(layout: &Layout) -> String {
    format!(
        "{PREAMBLE}rm -f {agent}\npkill -f {program} || true\nrm -rf {helper} {data}\n",
        agent = quoted(&layout.agent),
        program = text_quoted(&format!(
            "^{}",
            regex_text(&layout.program().to_string_lossy())
        )),
        helper = quoted(&layout.helper),
        data = quoted(&layout.data),
    )
}

fn regex_text(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if "\\.+*?()[]{}^$|".contains(c) {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect()
}

/// The AppleScript that runs `script` as root after the password window with `prompt`.
pub fn admin_applescript(script: &str, prompt: &str) -> String {
    let text = |value: &str| {
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    };
    format!(
        "do shell script \"{}\" with prompt \"{}\" with administrator privileges\n",
        text(script),
        text(prompt)
    )
}

#[cfg(test)]
mod tests;
