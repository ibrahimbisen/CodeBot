//! `WorkflowTriggers` of `src/backend/workflows/workflow-triggers.ts`: the schedule triggers of the workflows, as one
//! source of the app's routine timer (`codebot_workflows::timer::DueSource`).
//!
//! One pass reads the due triggers. Each one moves its next due time on first (missed times collapse into one run at
//! the newest time; a `once` trigger ends; a schedule with no next time is tried again in 1 hour and shows a problem), then starts its run at that time
//! (`Workflows::start_scheduled`). A trigger that fails is logged and the pass goes on.
use super::service::Workflows;
use codebot_workflows::schedule::{collapse_missed, parse_js_date, to_iso};
use codebot_workflows::scheduler::{BoxFuture, Cause};
use codebot_workflows::timer::DueSource;
use serde_json::Value;
use std::sync::Arc;

/// The wait before a schedule with no computable next time is tried again.
const RETRY_MS: i64 = 60 * 60 * 1000;

pub struct WorkflowTriggers {
    workflows: Arc<Workflows>,
}

impl WorkflowTriggers {
    pub fn new(workflows: Arc<Workflows>) -> Arc<Self> {
        Arc::new(Self { workflows })
    }

    /// `#advance(trigger, now)`: the time of the run to start, or none when the trigger moved on elsewhere.
    fn advance(workflows: &Workflows, db: &codebot_db::store::CodeBotDb, due: &Value, now_ms: i64) -> crate::fail::Outcome<Option<String>> {
        let due_at = due["dueAt"].as_str().unwrap_or_default().to_owned();
        let zone = due["timezone"].as_str().filter(|zone| !zone.is_empty()).map_or_else(|| workflows.zone(), str::to_owned);
        let once = due["schedule"]["kind"] == "once";
        let key = format!("{}/{}", due["workflowId"].as_str().unwrap_or_default(), due["nodeId"].as_str().unwrap_or_default());
        let occurrence = match parse_js_date(&due_at) {
            Some(from) if !once => collapse_missed(&due["schedule"], &zone, from, now_ms).map_err(|error| format!("{error:?}")),
            None if !once => Err("The due time could not be read.".to_owned()),
            _ => {
                workflows.set_schedule_problem(&key, false);
                return workflows.with_store(db, |store| Ok(store.advance_trigger(due, None, now_ms)?.then_some(due_at)));
            }
        };
        match occurrence {
            Ok((scheduled_for, next_run_at)) => {
                workflows.set_schedule_problem(&key, false);
                workflows.with_store(db, |store| {
                    Ok(store.advance_trigger(due, Some(&to_iso(next_run_at)), now_ms)?.then(|| to_iso(scheduled_for)))
                })
            }
            Err(cause) => {
                // Keep the schedule alive: retry later, and show the problem on the workflow.
                tracing::warn!(workflow_id = %due["workflowId"].as_str().unwrap_or_default(), timezone = %zone, %cause,
                    "The next time of a workflow schedule could not be computed; CodeBot retries in 1 hour.");
                workflows.set_schedule_problem(&key, true);
                workflows.with_store(db, |store| {
                    store.advance_trigger(due, Some(&to_iso(now_ms + RETRY_MS)), now_ms)?;
                    Ok(None)
                })
            }
        }
    }
}

impl DueSource for WorkflowTriggers {
    fn next_due_at(&self) -> Option<String> {
        let workflows = &self.workflows;
        match workflows.db.run(|db| workflows.with_store(db, |store| store.next_trigger_due_at())) {
            Ok(due) => due,
            Err(failure) => {
                tracing::warn!(cause = %failure.message, "The next workflow schedule time could not be read.");
                None
            }
        }
    }

    fn process_due<'a>(&'a self, now_ms: i64, active: &'a (dyn Fn() -> bool + Sync)) -> BoxFuture<'a, Result<(), Cause>> {
        Box::pin(async move {
            let due = self
                .workflows
                .blocking(move |this, db| this.with_store(db, |store| store.due_triggers(now_ms)))
                .await
                .map_err(|failure| failure.message)?;
            for trigger in due {
                if !active() {
                    break;
                }
                let workflow_id = trigger["workflowId"].as_str().unwrap_or_default().to_owned();
                let node_id = trigger["nodeId"].as_str().unwrap_or_default().to_owned();
                let probe = trigger.clone();
                let advanced =
                    self.workflows.blocking(move |this, db| Self::advance(this, db, &probe, now_ms)).await;
                let started = match advanced {
                    Ok(scheduled_for) => {
                        self.workflows.changed(&workflow_id, None);
                        match scheduled_for {
                            Some(at) => self.workflows.start_scheduled(workflow_id.clone(), node_id.clone(), at).await,
                            None => Ok(()),
                        }
                    }
                    Err(failure) => Err(failure),
                };
                if let Err(failure) = started {
                    tracing::warn!(workflow_id = %workflow_id, node_id = %node_id, cause = %failure.message,
                        "A workflow schedule trigger did not start its run.");
                }
            }
            Ok(())
        })
    }
}
