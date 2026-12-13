//! Problem codes. The same strings appear in a `failed` status (`code`) and in a JSON-RPC error's `data.reason`, so
//! the renderer can show one sentence per code.
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Code {
    /// `CODEBOT_VELM` is off.
    VelmDisabled,
    /// This OS is not supported yet (Linux).
    VelmUnsupported,
    /// No velmd binary was found.
    VelmdNotFound,
    /// No usable data folder (none known, refused, cannot be created).
    VelmDataDir,
    /// Another process uses this Velm data folder (another CodeBot, or a velmd that holds its lock).
    VelmDataInUse,
    /// The OS could not start velmd.
    VelmdSpawnFailed,
    /// velmd did not print its ready line in time.
    VelmdStartTimeout,
    /// velmd ended (before it was ready, or while it ran).
    VelmdExited,
    /// velmd refused its arguments, token or folder (exit 64). Retrying cannot help.
    VelmdUsage,
    /// velmd does not speak the sidecar API this host needs.
    VelmdTooOld,
    /// velmd stopped answering its health check.
    VelmdUnhealthy,
    /// velmd is not ready (it is starting or restarting) and did not become ready in time.
    VelmUnavailable,
    /// Velm was stopped while the call waited.
    VelmStopped,
    /// The app is closing.
    VelmShuttingDown,
    /// No board has this id.
    VelmBoardNotFound,
    /// velmd answered a board request with an error.
    VelmdHttp,
    /// The call's parameters are wrong.
    VelmInvalidParams,
    /// The change needs Velm to be stopped first.
    VelmRunning,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VelmDisabled => "VELM_DISABLED",
            Self::VelmUnsupported => "VELM_UNSUPPORTED",
            Self::VelmdNotFound => "VELMD_NOT_FOUND",
            Self::VelmDataDir => "VELM_DATA_DIR",
            Self::VelmDataInUse => "VELM_DATA_IN_USE",
            Self::VelmdSpawnFailed => "VELMD_SPAWN_FAILED",
            Self::VelmdStartTimeout => "VELMD_START_TIMEOUT",
            Self::VelmdExited => "VELMD_EXITED",
            Self::VelmdUsage => "VELMD_USAGE",
            Self::VelmdTooOld => "VELMD_TOO_OLD",
            Self::VelmdUnhealthy => "VELMD_UNHEALTHY",
            Self::VelmUnavailable => "VELM_UNAVAILABLE",
            Self::VelmStopped => "VELM_STOPPED",
            Self::VelmShuttingDown => "VELM_SHUTTING_DOWN",
            Self::VelmBoardNotFound => "VELM_BOARD_NOT_FOUND",
            Self::VelmdHttp => "VELMD_HTTP",
            Self::VelmInvalidParams => "VELM_INVALID_PARAMS",
            Self::VelmRunning => "VELM_RUNNING",
        }
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A code with an English sentence for logs and the status. `status` is velmd's HTTP status for `VELMD_HTTP`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub code: Code,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

impl Problem {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            status: None,
        }
    }

    pub fn http(status: u16, message: impl Into<String>) -> Self {
        Self {
            code: Code::VelmdHttp,
            message: message.into(),
            status: Some(status),
        }
    }

    pub fn disabled() -> Self {
        Self::new(Code::VelmDisabled, "Velm is off. Set CODEBOT_VELM=1 to turn it on.")
    }

    pub fn unsupported(os: &str) -> Self {
        Self::new(Code::VelmUnsupported, format!("Velm is not available on {os} yet."))
    }

    pub fn shutting_down() -> Self {
        Self::new(Code::VelmShuttingDown, "The app is closing.")
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Problem {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_serialize_as_their_names() {
        for code in [
            Code::VelmDisabled,
            Code::VelmdNotFound,
            Code::VelmDataInUse,
            Code::VelmdHttp,
            Code::VelmRunning,
        ] {
            assert_eq!(
                serde_json::to_value(code).unwrap(),
                serde_json::Value::String(code.as_str().to_owned())
            );
        }
        let problem = serde_json::to_value(Problem::http(404, "no such board")).unwrap();
        assert_eq!(
            problem,
            serde_json::json!({ "code": "VELMD_HTTP", "message": "no such board", "status": 404 })
        );
        let plain = serde_json::to_value(Problem::disabled()).unwrap();
        assert!(plain.get("status").is_none());
    }
}
