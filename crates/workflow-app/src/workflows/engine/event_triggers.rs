//! The triggers that an event from outside starts: a delivery of GitHub (`receiveGitHub`, `githubOffline`) and of a
//! webhook (`receiveWebhook`) of src/backend/workflows/workflows.ts. The relay socket checks who sent an event (the
//! host events verify a webhook's signature) before it comes here.
use std::collections::HashSet;
use std::sync::Arc;

use codebot_db::store::CodeBotDb;
use codebot_workflows::answers::{answer_problem_names, webhook_answer_event};
use codebot_workflows::events::workflow_webhook_payload;
use codebot_workflows::github::{Facts, event_facts, filter_refuses, trigger_matches, trigger_repositories, workflow_payload};
use serde_json::{Value, json};

use super::super::contract::one_of;
use super::super::github;
use super::super::service::{Workflows, new_id};
use super::{Origin, find_node, node_of, store_failure};
use crate::fail::{Failure, Outcome};
use crate::js;

/// `GITHUB_SELF_WINDOW_MS`: how long an event of the app's own change does not start the workflow that made it.
const GITHUB_SELF_WINDOW_MS: i64 = 60 * 60_000;
/// `OFFLINE_MERGE_MS`.
const OFFLINE_MERGE_MS: i64 = 2 * 60_000;
/// `WORKFLOW_GITHUB_DELIVERY_LIMIT`.
const DELIVERY_LIMIT: i64 = 50;
/// `INPUT_LIMITS.workflowWebhookPayload`.
const WEBHOOK_PAYLOAD_LIMIT: usize = 64_000;
/// `RECEIPT_RETENTION_MS`.
const RECEIPT_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// One GitHub trigger of a running workflow.
struct Trigger {
    workflow_id: String,
    node: Value,
}

struct Delivery<'a> {
    trigger: &'a Trigger,
    delivery_id: &'a str,
    facts: &'a Facts,
    received_at: &'a str,
}

impl Delivery<'_> {
    /// The Rust call of `addDelivery`.
    fn write(&self, outcome: &str, reason: Option<&str>, run_id: Option<&str>, payload: Option<&str>) -> Value {
        let item = &self.facts.item;
        json!({
            "args": [
                self.trigger.workflow_id, self.trigger.node["id"], self.delivery_id, self.trigger.node["fields"]["event"],
                item.repository, item.number, i64::from(item.pull_request), item.title, self.received_at, outcome, reason,
                run_id, payload, i64::from(self.facts.caused_by_bot),
            ],
            "workflowId": self.trigger.workflow_id, "nodeId": self.trigger.node["id"], "limit": DELIVERY_LIMIT,
        })
    }
}

fn query(db: &CodeBotDb, op: &str, args: Value) -> Outcome<bool> {
    let answer = codebot_db::workflow_runs::call(db, "q", &json!({ "op": op, "args": args })).map_err(Failure::from)?;
    Ok(!answer.is_null())
}

fn call(db: &CodeBotDb, op: &str, input: &Value) -> Outcome<()> {
    codebot_db::workflow_runs::call(db, op, input).map_err(Failure::from)?;
    Ok(())
}

/// `selfCaused`: the event is of a change that this workflow sends now, or of an object that it made.
fn self_caused(db: &CodeBotDb, delivery: &Delivery) -> Outcome<bool> {
    let since = js::iso(js::now_ms() - GITHUB_SELF_WINDOW_MS);
    let (workflow_id, item) = (&delivery.trigger.workflow_id, &delivery.facts.item);
    if query(db, "ghSending", json!([workflow_id, item.repository, item.number, since]))? {
        return Ok(true);
    }
    match &delivery.facts.object_key {
        Some(key) => query(db, "ghObjectSeen", json!([workflow_id, item.repository, item.number, since, key])),
        None => Ok(false),
    }
}

/// `itemBusy`: a run of this item is open, or an event of it waits already.
fn item_busy(db: &CodeBotDb, workflow_id: &str, item: &Value) -> Outcome<bool> {
    Ok(github::run_open(db, workflow_id, item)?
        || query(db, "ghNextWaiting", json!([workflow_id, item["repository"], item["number"]]))?)
}

impl Workflows {
    fn github_triggers(&self, db: &CodeBotDb) -> Outcome<Vec<Trigger>> {
        let listed = self.with_store(db, |store| store.list_with_graphs())?;
        let mut triggers = Vec::new();
        for item in &listed {
            if item["summary"]["paused"] == true || item["needsNewerApp"] == true {
                continue;
            }
            let workflow_id = item["summary"]["id"].as_str().unwrap_or_default();
            for node in item["graph"]["nodes"].as_array().into_iter().flatten() {
                if !trigger_repositories(node).is_empty() && one_of(github::EVENTS, &node["fields"]["event"]) {
                    triggers.push(Trigger { workflow_id: workflow_id.to_owned(), node: node.clone() });
                }
            }
        }
        Ok(triggers)
    }

    /// `receiveGitHub({ event, deliveryId, body })`: `saved` when a trigger listens to the event, else `unwatched`.
    pub async fn receive_github(self: &Arc<Self>, event: &str, delivery_id: &str, body: &Value) -> Outcome<&'static str> {
        let bot = self.github_side().app_slug();
        let Some(facts) = event_facts(event, body, bot.as_deref()) else { return Ok("unwatched") };
        let _turn = self.lock.lock().await;
        let received_at = js::iso(js::now_ms());
        let mut triggers = self.blocking(|this, db| this.github_triggers(db)).await?;
        triggers.retain(|trigger| trigger_matches(&trigger.node, &facts));
        if triggers.is_empty() {
            return Ok("unwatched");
        }
        for trigger in triggers {
            self.receive_for_trigger(&trigger, delivery_id, &facts, &received_at).await?;
        }
        Ok("saved")
    }

    async fn receive_for_trigger(self: &Arc<Self>, trigger: &Trigger, delivery_id: &str, facts: &Facts, received_at: &str) -> Outcome<()> {
        let delivery = Delivery { trigger, delivery_id, facts, received_at };
        let workflow_id = trigger.workflow_id.clone();
        let node_id = trigger.node["id"].as_str().unwrap_or_default().to_owned();
        let seen = json!([workflow_id, node_id, delivery_id]);
        if self.blocking(move |_, db| query(db, "ghHasDelivery", seen)).await? {
            return Ok(());
        }
        self.changed(&workflow_id, None);
        let fields = trigger.node["fields"].as_object().cloned().unwrap_or_default();
        let item = facts.to_value()["item"].clone();
        let payload = workflow_payload(&node_id, delivery_id, fields["event"].as_str().unwrap_or_default(), facts, received_at);
        let skipped = |reason: &str| delivery.write("skipped", Some(reason), None, None);
        let refused = if filter_refuses(&fields, facts) {
            Some("filter")
        } else if facts.caused_by_bot {
            let probe = Trigger { workflow_id: trigger.workflow_id.clone(), node: trigger.node.clone() };
            let (probe_facts, probe_item) = (facts.clone(), item.clone());
            self.blocking(move |_, db| {
                let delivery = Delivery { trigger: &probe, delivery_id: "", facts: &probe_facts, received_at: "" };
                if self_caused(db, &delivery)? {
                    return Ok(Some("self"));
                }
                Ok(Self::chain_too_long(db, &probe_item)?.then_some("chain"))
            })
            .await?
        } else {
            None
        };
        if let Some(reason) = refused {
            let write = skipped(reason);
            return self.blocking(move |_, db| call(db, "ghAddDelivery", &write)).await;
        }
        let (busy_id, busy_item) = (workflow_id.clone(), item.clone());
        if self.blocking(move |_, db| item_busy(db, &busy_id, &busy_item)).await? {
            let write = delivery.write("waiting", None, None, Some(&payload));
            return self.blocking(move |_, db| call(db, "ghAddDelivery", &write)).await;
        }
        let detail_id = workflow_id.clone();
        let detail = self.blocking(move |this, db| this.with_store(db, |store| store.detail(&detail_id))).await?;
        let Some(detail) = detail else {
            let write = skipped("refused");
            return self.blocking(move |_, db| call(db, "ghAddDelivery", &write)).await;
        };
        let origin = Origin {
            source: "github",
            scheduled_for: None,
            idempotency_key: format!("github:{node_id}:{delivery_id}"),
            payload: Some(payload),
        };
        // The run and its delivery are written in one transaction.
        let started = delivery.write("started", None, None, None);
        let caused_by_bot = facts.caused_by_bot;
        let delivery_key = delivery_id.to_owned();
        let (run_workflow, run_node) = (workflow_id.clone(), node_id.clone());
        let writes = Box::new(move |run_id: &str, started_at: &str| {
            let mut input = started.clone();
            input["args"][11] = json!(run_id);
            vec![
                github::run_write(&json!({
                    "runId": run_id, "workflowId": run_workflow, "nodeId": run_node, "deliveryId": delivery_key,
                    "item": item, "causedByBot": caused_by_bot, "startedAt": started_at,
                })),
                json!({ "op": "ghAddDelivery", "input": input }),
            ]
        });
        match self.begin(detail, Some(trigger.node.clone()), origin, writes).await {
            Ok(_) => Ok(()),
            Err(failure) if store_failure(&failure) => {
                tracing::warn!(workflow_id = %workflow_id, node_id = %node_id, cause = %failure.message, "A GitHub event did not start a workflow run.");
                let write = skipped("refused");
                self.blocking(move |_, db| call(db, "ghAddDelivery", &write)).await
            }
            Err(failure) => Err(failure),
        }
    }

    /// `githubOffline(from, to)` (ms since the epoch): the events of this time are lost; each trigger shows it.
    pub async fn github_offline(self: &Arc<Self>, from: u64, to: u64) -> Outcome<()> {
        let _turn = self.lock.lock().await;
        let workflows = self
            .blocking(move |this, db| {
                let triggers = this.github_triggers(db)?;
                if triggers.is_empty() {
                    return Ok(Vec::new());
                }
                let listed: Vec<Value> = triggers
                    .iter()
                    .map(|trigger| {
                        json!({ "workflowId": trigger.workflow_id, "nodeId": trigger.node["id"], "event": trigger.node["fields"]["event"] })
                    })
                    .collect();
                let at = |ms: u64| js::iso(i64::try_from(ms).unwrap_or(i64::MAX));
                call(db, "ghAddOffline", &json!({ "triggers": listed, "from": at(from), "to": at(to), "mergeMs": OFFLINE_MERGE_MS, "limit": DELIVERY_LIMIT }))?;
                Ok(triggers.into_iter().map(|trigger| trigger.workflow_id).collect::<HashSet<_>>().into_iter().collect())
            })
            .await?;
        for workflow_id in workflows {
            self.changed(&workflow_id, None);
        }
        Ok(())
    }

    /// `receiveWebhook({ workflowId, nodeId, event })` of a verified request: `WorkflowWebhookResult`.
    pub async fn receive_webhook(self: &Arc<Self>, delivery: &Value) -> Outcome<Value> {
        let _turn = self.lock.lock().await;
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let (workflow_id, node_id) = (text(&delivery["workflowId"]), text(&delivery["nodeId"]));
        let event = &delivery["event"];
        let (delivery_id, received_at) = (text(&event["deliveryId"]), text(&event["receivedAt"]));
        let detail_id = workflow_id.clone();
        let detail = self.blocking(move |this, db| this.with_store(db, |store| store.detail(&detail_id))).await?;
        let trigger = detail.as_ref().and_then(|detail| find_node(&detail["graph"], &node_id));
        let (Some(detail), Some(trigger)) =
            (detail, trigger.filter(|node| node["kind"] == "trigger" && node["fields"]["trigger"] == "webhook"))
        else {
            return Ok(json!({ "kind": "gone" }));
        };
        let cutoff = js::iso(codebot_workflows::jsdate::parse(&received_at).map_or_else(js::now_ms, |ms| ms as i64) - RECEIPT_RETENTION_MS);
        let receipt = json!({
            "workflowId": workflow_id, "nodeId": node_id, "deliveryId": delivery_id, "receivedAt": received_at, "cutoff": cutoff,
        });
        let seen = json!([workflow_id, node_id, delivery_id, receipt["cutoff"]]);
        if self.blocking(move |_, db| query(db, "hasReceipt", seen)).await? {
            return Ok(json!({ "kind": "duplicate" }));
        }
        let with = |status: &str, reason: Option<&str>, run_id: Option<&str>| {
            let mut input = receipt.clone();
            input["receiptId"] = json!(new_id());
            input["status"] = json!(status);
            input["reason"] = json!(reason);
            input["runId"] = json!(run_id);
            input
        };
        let ignore = async |reason: &str| -> Outcome<Value> {
            let input = with("ignored", Some(reason), None);
            self.blocking(move |_, db| call(db, "addReceipt", &input)).await?;
            Ok(json!({ "kind": "ignored", "reason": reason }))
        };
        if detail["summary"]["paused"] == true {
            return ignore("refused").await;
        }
        let Some(node) = node_of(&trigger) else { return Ok(json!({ "kind": "gone" })) };
        let checked = match webhook_answer_event(&node, event) {
            Ok(checked) => checked,
            Err(problems) => {
                tracing::warn!(workflow_id = %workflow_id, node_id = %node_id, fields = %answer_problem_names(&problems), "A workflow webhook request did not match the trigger's answer fields.");
                return Ok(json!({ "kind": "bad-answer" }));
            }
        };
        let payload = workflow_webhook_payload(&js::stringify(&json!({
            "version": 1,
            "id": checked["deliveryId"],
            "triggerId": node_id,
            "type": checked["eventType"],
            "occurredAt": checked["occurredAt"],
            "receivedAt": checked["receivedAt"],
            "data": checked["data"],
        })));
        if codebot_workflows::js_len(&payload) > WEBHOOK_PAYLOAD_LIMIT {
            return Ok(json!({ "kind": "too-large" }));
        }
        let open_id = workflow_id.clone();
        let open = self.blocking(move |_, db| Ok(Self::runs(db).open_runs()?.iter().any(|run| run.workflow_id == open_id))).await?;
        if open {
            return ignore("busy").await;
        }
        let origin = Origin {
            source: "webhook",
            scheduled_for: None,
            idempotency_key: format!("webhook:{node_id}:{delivery_id}"),
            payload: Some(payload),
        };
        let started = with("started", None, None);
        let writes = Box::new(move |run_id: &str, _: &str| {
            let mut input = started.clone();
            input["runId"] = json!(run_id);
            vec![json!({ "op": "addReceipt", "input": input })]
        });
        match self.begin(detail, Some(trigger), origin, writes).await {
            Ok((_, false)) => Ok(json!({ "kind": "duplicate" })),
            Ok((run, true)) => Ok(json!({ "kind": "started", "run": run.public() })),
            Err(failure) if store_failure(&failure) => {
                tracing::warn!(workflow_id = %workflow_id, node_id = %node_id, cause = %failure.message, "A workflow webhook request did not start a run.");
                ignore("refused").await
            }
            Err(failure) => Err(failure),
        }
    }
}
