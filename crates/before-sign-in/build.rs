//! The app checks the version of its host, so this program carries the version of the app.
fn main() {
    // As for the lock screen service: libraries come from the Windows system folder only.
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|kind| kind == "msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
    println!("cargo:rerun-if-changed=../../package.json");
    let package = std::fs::read_to_string("../../package.json").unwrap_or_default();
    let version = package.lines().find_map(|line| line.trim().strip_prefix("\"version\": \"")).and_then(|rest| rest.split('"').next());
    println!("cargo:rustc-env=CODEBOT_APP_VERSION={}", version.unwrap_or("0.0.0"));
}
