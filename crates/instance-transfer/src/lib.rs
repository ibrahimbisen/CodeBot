//! The instance transfer (`src/main/instance-transfer-*.ts`): one file that moves agents with their skills,
//! routines, memories and files, the channels and the app settings to another install. The user data in it must
//! come back exactly, so every step is checked against outputs recorded from the TypeScript app
//! (`tools/transfer-fixtures.ts`).
pub mod manifest;
pub mod copy;
pub mod inputs;
pub mod zip;
pub mod redaction;
pub mod runs;
pub mod schedule;
pub mod ports;
pub mod preferences;
pub mod workspace;
pub mod parts;
pub mod history;
pub mod channels;
pub mod shared_skills;
pub mod webhooks;
pub mod members;
pub mod workflows;
pub mod service;
pub mod handlers;
pub mod extras;
pub mod server_preferences;
pub mod identity;
pub mod settings_apply;
pub mod ttl;
pub mod remote;
pub mod remote_chunks;
mod uploads;
