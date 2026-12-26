//! The app checks the version of its host, so this program carries the version of the app.
fn main() {
    println!("cargo:rerun-if-changed=../../package.json");
    let package = std::fs::read_to_string("../../package.json").unwrap_or_default();
    let version = package.lines().find_map(|line| line.trim().strip_prefix("\"version\": \"")).and_then(|rest| rest.split('"').next());
    println!("cargo:rustc-env=CODEBOT_APP_VERSION={}", version.unwrap_or("0.0.0"));
}
