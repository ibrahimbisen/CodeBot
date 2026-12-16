//! The rows that a payment source (Stripe) keeps in the CRM (src/backend/crm/crm-source-store.ts). One copy, with the
//! CRM rules in `codebot_db::crm::source_store` (also the `db:crm.source*` writes); this path keeps the imports of the
//! CRM channels.
pub use codebot_db::crm::source_store::*;
