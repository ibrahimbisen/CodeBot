//! The CRM tables (src/backend/crm/crm-store.ts). The rules are one copy in `codebot_db::crm::store` (also the
//! `db:crm.*` writes of the TypeScript app); this module gives their failures the errors of the CRM channels
//! ([`from_db`], at `Crm::with_store`) and keeps the app's clock and ids.
use std::sync::Arc;

pub use codebot_db::crm::store::*;

use crate::error::{ChannelError, Thrown};
use crate::sql::Fail;

/// The failure of a CRM channel call: a `CrmError`, or a throw as the channel sends it.
pub type CrmFail = Fail<CrmError>;
pub type CrmResult<T> = Result<T, CrmFail>;

pub fn missing<T>(message: &str) -> CrmResult<T> {
    Err(Fail::Expected(CrmError::missing(message)))
}

pub fn refused<T>(message: &str) -> CrmResult<T> {
    Err(Fail::Expected(CrmError::refused(message)))
}

/// A failure of the CRM rules as a channel failure: the same `CrmError`; a defect keeps its message and its `code`
/// (`ERR_SQLITE_ERROR` of a failed statement).
pub fn from_db(fail: codebot_db::crm::sql::Fail<CrmError>) -> CrmFail {
    match fail {
        codebot_db::crm::sql::Fail::Expected(error) => Fail::Expected(error),
        codebot_db::crm::sql::Fail::Defect(defect) => Fail::Defect(ChannelError::thrown(&Thrown {
            message: &defect.message,
            code: defect.code,
            ..Thrown::default()
        })),
    }
}

/// The error of a failed call, as `Effect.runPromise` rejects it (`errorReference` gives `code/<code>`).
pub fn channel_error(fail: CrmFail) -> ChannelError {
    match fail {
        Fail::Expected(error) => ChannelError::tagged("CrmError", error.code, error.message),
        Fail::Defect(error) => error,
    }
}

/// `Date.now()`.
pub fn system_clock() -> Clock {
    Arc::new(crate::js::now_ms)
}

pub fn random_ids() -> Ids {
    Arc::new(new_crm_id)
}

/// `newCrmId()`: 16 random bytes in hex.
pub fn new_crm_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        bytes = *uuid::Uuid::new_v4().as_bytes();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_of_the_rules_keep_their_channel_errors() {
        use codebot_db::crm::sql::{Defect, Fail as DbFail};
        let refused = from_db(DbFail::Expected(CrmError::refused("No.")));
        assert_eq!(refused, Fail::Expected(CrmError::refused("No.")));
        assert_eq!(channel_error(refused), ChannelError::tagged("CrmError", "refused", "No."));
        let plain = from_db(DbFail::Defect(Defect::plain("Invalid SQLite column x.")));
        assert_eq!(plain, Fail::Defect(ChannelError::plain("Invalid SQLite column x.")));
        let sqlite = from_db(DbFail::Defect(Defect { message: "no such table: t".into(), code: Some("ERR_SQLITE_ERROR") }));
        let expected = ChannelError::thrown(&Thrown {
            message: "no such table: t",
            code: Some("ERR_SQLITE_ERROR"),
            ..Thrown::default()
        });
        assert_eq!(sqlite, Fail::Defect(expected));
        assert_eq!(new_crm_id().len(), 32);
    }
}
