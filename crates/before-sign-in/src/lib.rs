//! The host of a PC at its sign-in screen. It is the same Team API, WebRTC transport and remote screen as in the app,
//! with three limits: only the owner gets a session, only the routes of [`allowed`] answer, and the screen and the
//! input are the secure desktop of the lock screen part, so nothing exists here once somebody signs in.
pub mod account;
pub mod screen;
pub mod serve;

/// Every other request answers "not available": no agents, files, terminals, settings, people or clipboard.
pub fn allowed(method: &str, path: &str, upgrade: bool) -> bool {
    const SESSIONS: &str = "/v1/remote-screen/sessions";
    let session = path == SESSIONS || path.strip_prefix(SESSIONS).is_some_and(|rest| rest.starts_with('/') && !rest.contains(".."));
    if upgrade {
        return path == "/v1/events" || (session && path.ends_with("/stream"));
    }
    match path {
        "/v1/compatibility" | "/v1/identity" | "/v1/remote-screen/capabilities" => method == "GET",
        "/v1/remote-screen/setup" => method == "POST",
        "/v1/remote-screen/display" => method == "PUT",
        _ => session && matches!(method, "GET" | "POST" | "DELETE"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_remote_screen_answers() {
        for (method, path) in [("GET", "/v1/compatibility"), ("GET", "/v1/remote-screen/capabilities"), ("POST", "/v1/remote-screen/sessions"), ("GET", "/v1/remote-screen/sessions/ab-1/viewer")] {
            assert!(allowed(method, path, false), "{method} {path}");
        }
        assert!(allowed("GET", "/v1/remote-screen/sessions/ab-1/stream", true));
        assert!(allowed("GET", "/v1/events", true));
    }

    #[test]
    fn nothing_else_answers() {
        for path in [
            "/v1/agents", "/v1/agents/a/queue", "/v1/files", "/v1/explorer/read", "/v1/terminal", "/v1/vault", "/v1/team/members", "/v1/team/invites", "/v1/direct/messages",
            "/v1/auth/account", "/v1/join/account", "/v1/auth/login", "/v1/server/safe-mode", "/v1/remote-screen/test", "/v1/remote-screen/sessionsx",
            "/v1/remote-screen/sessions/../../agents", "/",
        ] {
            for method in ["GET", "POST", "PATCH", "DELETE"] {
                assert!(!allowed(method, path, false), "{method} {path}");
            }
            assert!(!allowed("GET", path, true), "{path}");
        }
        assert!(!allowed("GET", "/v1/browser/sessions/a/stream", true));
    }
}
