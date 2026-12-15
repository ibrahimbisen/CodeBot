//! Pure sub-modules of the agent runtime (plan S6), ported from `src/backend/agent`.
//!
//! Library only. Nothing here does I/O, and nothing in the app calls it yet (no adapter wired).
//! Every module is checked against fixtures recorded from the TypeScript functions
//! (`tools/record-fixtures.ts` writes `tests/fixtures/*.json`).

pub mod agent_client;
pub mod approval_automation;
pub mod attention_approvals;
pub mod attention_prompts;
pub mod boot_recovery;
pub mod cache_expiry;
pub mod compaction_runner;
pub mod context_budget;
pub mod conversation_order;
pub mod conversation_runtime;
pub mod delivery;
pub mod drain_scheduler;
pub mod display_references;
pub mod finish_check;
pub mod folder_access;
pub mod host_ports;
pub mod delta_buffer;
pub mod developer;
pub mod js_text;
pub mod mailbox_sync;
pub mod memory;
pub mod memory_review;
pub mod plan_continuation;
pub mod prompts;
pub mod provider_errors;
pub mod provider_request;
pub mod queue_controls;
pub mod queues;
pub mod quiet_runs;
pub mod read_gate;
pub mod redaction;
pub mod routine_extras;
pub mod routine_ops;
pub mod routine_scheduler;
pub mod routine_timer;
pub mod routine_tools;
pub mod schemas;
pub mod service;
pub mod service_clock;
pub mod snapshot_cache;
pub mod start_retry;
pub mod static_text;
pub mod step_details;
pub mod step_labels;
pub mod thread_items;
pub mod thread_lifecycle;
pub mod thread_registry;
pub mod tool_catalog;
pub mod tools;
pub mod tasks;
pub mod turn_core;
pub mod turn_lifecycle;
pub mod turn_slots;
pub mod turn_traces;
pub mod usage_collection;
pub mod usage_gate_runner;
pub mod usage_limit_gate;
pub mod usage_pricing;
pub mod waits;
pub mod waits_runner;
#[cfg(feature = "rpc")]
pub mod rpc;
