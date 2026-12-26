use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use super::*;

#[test]
fn only_a_later_version_is_an_update() {
    assert!(newer("0.81.43", "0.81.42"));
    assert!(newer("0.82.0", "0.81.99"));
    assert!(newer("0.81.100", "0.81.99"));
    for other in [
        "0.81.42",
        "0.81.41",
        "0.81",
        "0.81.42.1",
        "",
        "x.y.z",
        "0.81.43-beta",
    ] {
        assert!(!newer(other, "0.81.42"), "{other}");
    }
}

const PUBLIC_KEY: &str = include_str!("../tests/update-key.pub");
const SIGNATURE: &str = include_str!("../tests/signed.bin.sig");
const SIGNED: &[u8] = include_bytes!("../tests/signed.bin");

#[test]
fn an_update_needs_the_releases_signature() {
    assert!(update_signature_ok(SIGNED, SIGNATURE, PUBLIC_KEY));
    let mut changed = SIGNED.to_vec();
    changed[0] ^= 1;
    assert!(!update_signature_ok(&changed, SIGNATURE, PUBLIC_KEY));
    assert!(!update_signature_ok(SIGNED, SIGNATURE, ""));
    assert!(!update_signature_ok(SIGNED, "", PUBLIC_KEY));
}

#[test]
fn the_version_is_read_from_the_property_list() {
    let plist =
        "<dict>\n<key>CFBundleShortVersionString</key>\n\t<string>0.81.42</string>\n</dict>";
    assert_eq!(
        plist_string(plist, "CFBundleShortVersionString").as_deref(),
        Some("0.81.42")
    );
    assert_eq!(plist_string(plist, "CFBundleVersion"), None);
}

#[test]
fn the_agent_runs_at_the_login_window_only() {
    let plist = agent_plist(&Layout::system());
    assert_eq!(
        plist_string(&plist, "LimitLoadToSessionType").as_deref(),
        Some("LoginWindow")
    );
    assert!(!plist.contains("Aqua"));
    assert!(plist.contains("<string>/Library/PrivilegedHelperTools/app.codebot.desktop.loginwindow.app/Contents/MacOS/codebot-login-window</string>"));
}

#[test]
fn the_password_window_gets_the_script_unchanged() {
    let text = admin_applescript("echo \"a\\b\"\nexit", "Say \"yes\"");
    assert_eq!(
        text,
        "do shell script \"echo \\\"a\\\\b\\\"\\nexit\" with prompt \"Say \\\"yes\\\"\" with administrator privileges\n"
    );
}

struct Sandbox {
    folder: tempfile::TempDir,
    layout: Layout,
}

impl Sandbox {
    fn new() -> Self {
        let folder = tempfile::tempdir().expect("folder");
        let root = folder.path().join("it's a root");
        let layout = Layout {
            helper: root
                .join("PrivilegedHelperTools")
                .join(format!("{LABEL}.app")),
            agent: root.join("LaunchAgents").join(format!("{LABEL}.plist")),
            data: root.join("db"),
        };
        Self { folder, layout }
    }

    fn app(&self, identifier: &str) -> PathBuf {
        let app = self
            .folder
            .path()
            .join(format!("{identifier} app/CodeBot.app"));
        let bundle = app.join("Contents").join(IN_APP_BUNDLE);
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).expect("bundle");
        std::fs::copy("/usr/bin/true", bundle.join("Contents/MacOS").join(PROGRAM))
            .expect("program");
        let info = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{identifier}</string><key>CFBundleExecutable</key><string>{PROGRAM}</string></dict></plist>"
        );
        std::fs::write(bundle.join("Contents/Info.plist"), info).expect("info");
        let signed = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&bundle)
            .output()
            .expect("codesign");
        assert!(
            signed.status.success(),
            "{}",
            String::from_utf8_lossy(&signed.stderr)
        );
        app
    }

    fn run(&self, script: &str) -> i32 {
        let output = Command::new("/bin/sh")
            .args(["-c", script])
            .output()
            .expect("sh");
        if !output.status.success() {
            eprintln!("{}", String::from_utf8_lossy(&output.stderr));
        }
        output.status.code().unwrap_or(-1)
    }

    fn install(&self, app: &Path, hashed: &[u8]) -> i32 {
        let file = self.folder.path().join("setup file.json");
        std::fs::write(&file, b"{\"secret\":1}").expect("setup");
        let installed = Installed {
            app: app.to_string_lossy().into_owned(),
            host_id: "host".into(),
            key: "key".into(),
            private_network: false,
        };
        let requirement = format!("identifier \"{LABEL}\"");
        self.run(&install_script(
            &self.layout,
            &Install {
                app,
                provision: &file,
                provision_bytes: hashed,
                installed: &installed,
                requirement: &requirement,
            },
        ))
    }

    fn mode(&self, path: &Path) -> u32 {
        std::fs::metadata(path).expect("file").permissions().mode() & 0o777
    }
}

#[test]
fn install_then_remove_leaves_nothing() {
    let sandbox = Sandbox::new();
    let app = sandbox.app(LABEL);
    assert_eq!(sandbox.install(&app, b"{\"secret\":1}"), 0);
    let layout = &sandbox.layout;
    assert!(layout.installed());
    assert_eq!(
        std::fs::read(layout.provision()).expect("provision"),
        b"{\"secret\":1}"
    );
    assert_eq!(sandbox.mode(&layout.provision()), 0o600);
    assert_eq!(sandbox.mode(&layout.public()), 0o644);
    assert_eq!(sandbox.mode(&layout.agent), 0o644);
    assert_eq!(sandbox.mode(&layout.data), 0o755);
    assert_eq!(layout.read_public().expect("public").host_id, "host");
    assert_eq!(
        std::fs::read_dir(&layout.data).expect("data").count(),
        2,
        "no staging folder stays"
    );
    assert_eq!(sandbox.install(&app, b"{\"secret\":1}"), 0);
    assert_eq!(sandbox.run(&remove_script(layout)), 0);
    assert!(!layout.helper.exists() && !layout.agent.exists() && !layout.data.exists());
}

#[test]
fn a_program_of_another_signature_or_a_swapped_setup_file_installs_nothing() {
    let sandbox = Sandbox::new();
    let wrong = sandbox.app("app.example.other");
    assert_eq!(sandbox.install(&wrong, b"{\"secret\":1}"), EXIT_SIGNATURE);
    let changed = sandbox.app(LABEL);
    let program = changed
        .join("Contents")
        .join(IN_APP_BUNDLE)
        .join("Contents/MacOS")
        .join(PROGRAM);
    let mut bytes = std::fs::read(&program).expect("program");
    let middle = bytes.len() / 2 + 64;
    bytes[middle] ^= 0xff;
    std::fs::write(&program, bytes).expect("changed program");
    assert_eq!(sandbox.install(&changed, b"{\"secret\":1}"), EXIT_SIGNATURE);
    let good = sandbox.app(LABEL);
    assert_eq!(
        sandbox.install(&good, b"the content that the app wrote"),
        EXIT_SETUP
    );
    let layout = &sandbox.layout;
    assert!(!layout.helper.exists() && !layout.agent.exists() && !layout.provision().exists());
}

fn update_app(sandbox: &Sandbox, version: &str, program: &[u8]) -> PathBuf {
    let app = sandbox
        .folder
        .path()
        .join(format!("update {version} {}/CodeBot.app", program.len()));
    let bundle = app.join("Contents").join(IN_APP_BUNDLE);
    std::fs::create_dir_all(bundle.join("Contents/MacOS")).expect("bundle");
    std::fs::write(bundle.join("Contents/MacOS").join(PROGRAM), program).expect("program");
    let info = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{LABEL}</string><key>CFBundleExecutable</key><string>{PROGRAM}</string><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"
    );
    std::fs::write(bundle.join("Contents/Info.plist"), info).expect("info");
    let signed = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&bundle)
        .output()
        .expect("codesign");
    assert!(
        signed.status.success(),
        "{}",
        String::from_utf8_lossy(&signed.stderr)
    );
    std::fs::create_dir_all(app.join("Contents/Resources")).expect("resources");
    std::fs::write(app.join("Contents").join(IN_APP_SIGNATURE), SIGNATURE).expect("signature");
    app
}

#[test]
fn the_helper_updates_only_to_a_newer_genuine_version() {
    let sandbox = Sandbox::new();
    let layout = &sandbox.layout;
    std::fs::create_dir_all(&layout.data).expect("data");
    std::fs::create_dir_all(layout.program().parent().expect("folder")).expect("helper");
    std::fs::write(layout.program(), b"old").expect("old program");
    let requirement = format!("identifier \"{LABEL}\"");
    // Without root only the group can change: `localaccounts` or `everyone`, which every account is in.
    let owner = (std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&layout.data).expect("data")), 12);
    let take = |app: &Path, requirement: &str, public_key: &str| {
        let installed = Installed {
            app: app.to_string_lossy().into_owned(),
            host_id: "h".into(),
            key: "k".into(),
            private_network: false,
        };
        std::fs::write(
            layout.public(),
            serde_json::to_vec(&installed).expect("public"),
        )
        .expect("public");
        let result = Update {
            layout,
            requirement,
            public_key,
            current: "0.81.42",
            owner,
        }
        .take();
        assert!(
            !layout.data.join("update").exists(),
            "the staging folder is removed"
        );
        result
    };
    let old = || std::fs::read(layout.program()).expect("program") == b"old";

    for version in ["0.81.42", "0.81.1"] {
        assert_eq!(
            take(
                &update_app(&sandbox, version, SIGNED),
                &requirement,
                PUBLIC_KEY
            ),
            Ok(None)
        );
    }
    let good = update_app(&sandbox, "0.81.43", SIGNED);
    assert_eq!(
        take(&good, &requirement, ""),
        Ok(None),
        "a build without the key does not update"
    );
    assert!(take(&good, "identifier \"app.example.other\"", PUBLIC_KEY).is_err());
    assert!(
        take(
            &update_app(&sandbox, "0.81.44", b"another program"),
            &requirement,
            PUBLIC_KEY
        )
        .is_err()
    );
    assert!(old());
    assert_eq!(
        take(&good, &requirement, PUBLIC_KEY),
        Ok(Some("0.81.43".to_string()))
    );
    assert_eq!(std::fs::read(layout.program()).expect("program"), SIGNED);
    // The copy does not keep the owner of the files in the app bundle.
    for path in [layout.helper.clone(), layout.program()] {
        let file = std::fs::metadata(path).expect("file");
        assert_eq!(std::os::unix::fs::MetadataExt::gid(&file), owner.1);
    }
}
