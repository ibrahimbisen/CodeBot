//! The user service on a real systemd. Only with `CODEBOT_SYSTEMD_TEST=1`: it writes a unit of the current user.
#![cfg(target_os = "linux")]

use codebot_screen_x11::service;

#[test]
fn the_service_is_made_and_removed() {
    if std::env::var_os("CODEBOT_SYSTEMD_TEST").is_none() {
        return;
    }
    assert!(service::supported(), "no systemd for this user");
    assert!(!service::enabled());
    service::enable(std::path::Path::new("/bin/true")).unwrap();
    assert!(service::enabled());
    service::disable().unwrap();
    assert!(!service::enabled());
}
