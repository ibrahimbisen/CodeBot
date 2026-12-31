//! The errors of the transport: Electron's `RemoteWorkflowError` with its `cause`. The cause kinds that callers read
//! are kept: `GatewayError` of the host peer (status and code of the RPC error frame), `TeamFileTooLargeError`,
//! `TeamWebRtcRequestError` and `TeamWebRtcConnectError` of the client transport.
use std::fmt;

use crate::texts;

/// What the cause of a [`RtcError`] is (the class of the TS `cause`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    /// `new Error(message)`.
    Plain,
    /// `GatewayError(status, code, message)` (host peer): the RPC error frame carries them.
    Gateway { status: u16, code: String },
    /// `TeamFileTooLargeError` (413 `file_too_large` in an RPC error frame).
    FileTooLarge,
    /// `TeamWebRtcRequestError(status, code, message)` (client transport).
    Request { status: u16, code: String },
    /// `TeamWebRtcConnectError(code, message)` (client transport): the message and reference of `transportFailure`.
    Connect { code: String, reference: Option<String> },
    /// An error with a `code` such as jose's `ERR_JWT_EXPIRED` and its `claim` (`authenticationFailureReason` of the
    /// host peer logs them instead of the message).
    Auth { code: String, claim: Option<String> },
}

/// `RemoteWorkflowError({ cause })`: the message of the cause and its kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtcError {
    pub message: String,
    pub kind: ErrorKind,
}

impl RtcError {
    /// `new RemoteWorkflowError({ cause: new Error(message) })`.
    pub fn plain(message: impl Into<String>) -> Self {
        Self { message: message.into(), kind: ErrorKind::Plain }
    }

    /// `new RemoteWorkflowError({ cause: new Error(sourceText(key)) })`.
    pub fn text(key: &str) -> Self {
        Self::plain(texts::text(key))
    }

    /// `new GatewayError(status, code, message)`.
    pub fn gateway(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { message: message.into(), kind: ErrorKind::Gateway { status, code: code.into() } }
    }

    /// `new TeamFileTooLargeError(sourceText("error.remote.fileTooLarge"))`.
    pub fn file_too_large() -> Self {
        Self { message: texts::text("error.remote.fileTooLarge"), kind: ErrorKind::FileTooLarge }
    }

    pub fn file_too_large_for_web_path() -> Self {
        Self { message: texts::text("error.remote.fileTooLargeForWebPath"), kind: ErrorKind::FileTooLarge }
    }

    /// `new TeamWebRtcRequestError(status, code, message)`.
    pub fn request(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { message: message.into(), kind: ErrorKind::Request { status, code: code.into() } }
    }

    /// An error of the ticket check with its code (and claim).
    pub fn auth(code: impl Into<String>, claim: Option<String>, message: impl Into<String>) -> Self {
        Self { message: message.into(), kind: ErrorKind::Auth { code: code.into(), claim } }
    }

    /// The code of a request or gateway error.
    pub fn code(&self) -> Option<&str> {
        match &self.kind {
            ErrorKind::Gateway { code, .. } | ErrorKind::Request { code, .. } | ErrorKind::Connect { code, .. } => {
                Some(code)
            }
            _ => None,
        }
    }
}

impl fmt::Display for RtcError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RtcError {}

pub type RtcResult<T> = Result<T, RtcError>;
