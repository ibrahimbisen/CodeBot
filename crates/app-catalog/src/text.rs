//! The English texts (`sourceText`, packages/i18n/src/messages/en) that the channels of this crate send. A test
//! compares each one with the catalog.

pub const SECRET_STORAGE_UNAVAILABLE: &str = "System secret storage is unavailable.";
pub const REMOTE_SERVER_NOT_FOUND: &str = "Remote server not found.";

pub mod crm {
    pub const SERVER_TOO_OLD: &str =
        "The CRM does not work on a joined server yet. Open it on the computer that runs the server.";
    pub const CUSTOMER_MISSING: &str = "This customer no longer exists.";
    pub const PLAN_MISSING: &str = "This plan no longer exists.";
    pub const PAYMENT_MISSING: &str = "This payment no longer exists.";
    pub const TAG_MISSING: &str = "This tag no longer exists.";
    pub const STATUS_MISSING: &str = "This status no longer exists.";
    pub const PROPOSAL_MISSING: &str = "This suggestion no longer exists or was already decided.";
    pub const TAG_EXISTS: &str = "A tag with this name already exists.";
    pub const STATUS_EXISTS: &str = "A status with this name already exists.";
    pub const BUILTIN_STATUS: &str = "You cannot rename or delete a built-in status.";
    pub const TOO_MANY_STATUSES: &str = "The CRM has the maximum number of statuses. Delete a status first.";
    pub const TOO_MANY_TAGS: &str = "The CRM has the maximum number of tags. Delete a tag first.";
    pub const TOO_MANY_PLANS: &str = "This customer has the maximum number of plans. Delete a plan first.";
    pub const PAYMENT_PAID: &str = "This payment is paid. Mark it as not paid first.";
    pub const SPLIT_TOTAL: &str = "The parts must add up to the amount of the payment.";
    pub const PLAN_ENDS_BEFORE_START: &str = "A plan cannot end before it starts.";
    pub const CURRENCY_IN_USE: &str = "You cannot change the currency of a customer that has plans or payments.";
    pub const BAD_CURSOR: &str = "This page is no longer valid. Load the list again.";
    pub const INVALID_CHANGE: &str = "This change is not valid.";
    pub const TOO_MANY_PROPOSALS: &str =
        "There are too many suggestions that wait for a decision. Wait until a person decides them.";
    pub const SOURCE_OWNED: &str =
        "Stripe keeps this row. Change it in Stripe; the CRM gets the change at the next sync.";
    pub const SOURCE_CONNECTED: &str = "Stripe is already connected to this CRM.";
    pub const SOURCE_MISSING: &str = "This Stripe connection no longer exists.";
    pub const SOURCE_SECRET_KEY: &str =
        "This is a secret key, which can change your Stripe account. Make a restricted key with read access only.";
    pub const SOURCE_INVALID_KEY: &str = "Stripe does not accept this key. Copy the restricted key again.";
    pub const SOURCE_PERMISSION: &str =
        "This key cannot read customers, invoices, subscriptions, events and products. Give it read access to them.";
    pub const SOURCE_RATE_LIMITED: &str = "Stripe got too many requests. Try again in a minute.";
    pub const SOURCE_NETWORK: &str = "CodeBot cannot connect to Stripe. Check the internet connection.";
    pub const SOURCE_FAILED: &str = "Stripe sent an answer that CodeBot cannot read. Try again later.";
    pub const SOURCE_KEY_SAVE_FAILED: &str = "CodeBot cannot save the Stripe key on this computer.";
    pub const SETTINGS_SAVE_FAILED: &str = "CodeBot cannot save the CRM setting on this server.";
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// The value of `"key": "text"` in a catalog file (the text may start on the next line).
    fn catalog_value(source: &str, key: &str) -> Option<String> {
        let start = source.find(&format!("\"{key}\":"))? + key.len() + 3;
        let rest = source[start..].trim_start();
        let mut end = 1;
        let bytes = rest.as_bytes();
        while end < bytes.len() {
            match bytes[end] {
                b'\\' => end += 2,
                b'"' => break,
                _ => end += 1,
            }
        }
        serde_json::from_str(&rest[..=end]).ok()
    }

    pub(crate) fn assert_catalog(file: &str, pairs: &[(&str, &str)]) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en");
        let source = std::fs::read_to_string(root.join(file)).unwrap();
        for (key, value) in pairs {
            assert_eq!(catalog_value(&source, key).as_deref(), Some(*value), "{key} in {file}");
        }
    }

    #[test]
    fn texts_match_the_english_catalog() {
        assert_catalog("error/app.ts", &[("error.app.secretStorageUnavailable", SECRET_STORAGE_UNAVAILABLE)]);
        assert_catalog("error/remote.ts", &[("error.remote.serverNotFound", REMOTE_SERVER_NOT_FOUND)]);
        assert_catalog(
            "error/crm.ts",
            &[
                ("error.crm.serverTooOld", crm::SERVER_TOO_OLD),
                ("error.crm.customerMissing", crm::CUSTOMER_MISSING),
                ("error.crm.planMissing", crm::PLAN_MISSING),
                ("error.crm.paymentMissing", crm::PAYMENT_MISSING),
                ("error.crm.tagMissing", crm::TAG_MISSING),
                ("error.crm.statusMissing", crm::STATUS_MISSING),
                ("error.crm.proposalMissing", crm::PROPOSAL_MISSING),
                ("error.crm.tagExists", crm::TAG_EXISTS),
                ("error.crm.statusExists", crm::STATUS_EXISTS),
                ("error.crm.builtinStatus", crm::BUILTIN_STATUS),
                ("error.crm.tooManyStatuses", crm::TOO_MANY_STATUSES),
                ("error.crm.tooManyTags", crm::TOO_MANY_TAGS),
                ("error.crm.tooManyPlans", crm::TOO_MANY_PLANS),
                ("error.crm.paymentPaid", crm::PAYMENT_PAID),
                ("error.crm.splitTotal", crm::SPLIT_TOTAL),
                ("error.crm.planEndsBeforeStart", crm::PLAN_ENDS_BEFORE_START),
                ("error.crm.currencyInUse", crm::CURRENCY_IN_USE),
                ("error.crm.badCursor", crm::BAD_CURSOR),
                ("error.crm.invalidChange", crm::INVALID_CHANGE),
                ("error.crm.tooManyProposals", crm::TOO_MANY_PROPOSALS),
                ("error.crm.sourceOwned", crm::SOURCE_OWNED),
                ("error.crm.sourceConnected", crm::SOURCE_CONNECTED),
                ("error.crm.sourceMissing", crm::SOURCE_MISSING),
                ("error.crm.sourceSecretKey", crm::SOURCE_SECRET_KEY),
                ("error.crm.sourceInvalidKey", crm::SOURCE_INVALID_KEY),
                ("error.crm.sourcePermission", crm::SOURCE_PERMISSION),
                ("error.crm.sourceRateLimited", crm::SOURCE_RATE_LIMITED),
                ("error.crm.sourceNetwork", crm::SOURCE_NETWORK),
                ("error.crm.sourceFailed", crm::SOURCE_FAILED),
                ("error.crm.sourceKeySaveFailed", crm::SOURCE_KEY_SAVE_FAILED),
                ("error.crm.settingsSaveFailed", crm::SETTINGS_SAVE_FAILED),
            ],
        );
    }
}
