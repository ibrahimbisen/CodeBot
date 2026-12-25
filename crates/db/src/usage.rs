//! Usage tables (`agent_usage_*`): the parts of `database/agent-usage.ts` that need no price list.
//!
//! Ported: everything of `AgentUsage` except the report. `record` runs the price list (`pricing.rs`) inside its
//! transaction, so a sample is atomic; the caller sends the digest (sha-256 over JS `JSON.stringify`, computed in TS)
//! and the provider's reported-cost basis text. `recordSkillLoad` takes its cost from the caller.
//! NOT ported, by decision: `read`/`readHost` (the usage report). It is read-only, needs IANA time-zone math
//! (`Intl.DateTimeFormat`) and stays on TS reading the shared file. `recordUsageMessage` is ported
//! (`record_usage_message`) but its only caller runs inside a TS conversation transaction, so it moves with the
//! threads area (a Rust call from inside a TS write transaction would wait for the lock it holds).

use crate::line_json::parse_stored;
use crate::schema::{DbError, Result, now_iso};
use crate::pricing::{UsageTokens as PriceTokens, estimate_usage_cost};
use crate::store::{CodeBotDb, EventInput};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TOKEN_KEYS: [&str; 4] = ["uncachedInput", "cachedInput", "cacheCreation", "output"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTokens {
    pub uncached_input: Option<i64>,
    pub cached_input: Option<i64>,
    pub cache_creation: Option<i64>,
    pub output: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnModelUsage {
    pub provider: String,
    pub model: String,
    pub tokens: UsageTokens,
}

pub struct SkillLoadSample {
    pub agent_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub provider: String,
    pub model: String,
    pub skill: String,
    pub tokens: Option<i64>,
    /// `estimateUsageCost(...).cost`, computed by the caller (`None` when `tokens` is `None` or unpriced).
    pub cost: Option<f64>,
    pub occurred_at: String,
}

fn invalid(what: &str) -> DbError {
    DbError::Message(format!("Invalid {what}."))
}

fn token(value: Option<&Value>) -> Result<Option<i64>> {
    match value {
        Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => {
            let float = n.as_f64().unwrap_or(f64::NAN);
            if !float.is_finite() || float < 0.0 {
                return Err(invalid("analytics number"));
            }
            if float.fract() != 0.0 || float > 9_007_199_254_740_991.0 {
                return Err(invalid("analytics token count"));
            }
            Ok(Some(float as i64))
        }
        _ => Err(invalid("analytics number")),
    }
}

/// `decodeUsageTokens` on the stored `tokens_json`.
pub fn decode_usage_tokens(text: &str) -> Result<UsageTokens> {
    let value = parse_stored(text).map_err(|_| invalid("usage tokens"))?;
    let Some(map) = value.as_object() else { return Err(invalid("usage tokens")) };
    Ok(UsageTokens {
        uncached_input: token(map.get("uncachedInput"))?,
        cached_input: token(map.get("cachedInput"))?,
        cache_creation: token(map.get("cacheCreation"))?,
        output: token(map.get("output"))?,
    })
}

fn add(total: Option<i64>, value: Option<i64>) -> Option<i64> {
    Some(total? + value?)
}

pub struct AgentUsage<'a> {
    db: &'a CodeBotDb,
}

impl<'a> AgentUsage<'a> {
    pub fn new(db: &'a CodeBotDb) -> Self {
        Self { db }
    }

    pub fn collection_started_at(&self) -> Result<String> {
        self.db
            .connection()
            .query_row("SELECT applied_at FROM schema_migrations WHERE version = 15", [], |r| r.get(0))
            .optional()?
            .ok_or_else(|| DbError::Message("Analytics schema is unavailable.".into()))
    }

    pub fn reroute(&self, agent_id: &str, session_id: &str, turn_id: &str, model: &str) -> Result<()> {
        self.db.connection().execute(
            "UPDATE agent_usage_activity SET model = ? WHERE agent_id = ? AND activity_id = ?",
            params![model, agent_id, format!("turn:{session_id}:{turn_id}")],
        )?;
        Ok(())
    }

    pub fn turn_model(&self, agent_id: &str, session_id: &str, turn_id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .connection()
            .query_row(
                "SELECT model FROM agent_usage_activity WHERE agent_id = ? AND activity_id = ?",
                params![agent_id, format!("turn:{session_id}:{turn_id}")],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn start_turn(&self, agent_id: &str, session_id: &str, turn_id: &str, provider: &str, model: &str) -> Result<()> {
        self.db.connection().execute(
            "INSERT OR IGNORE INTO agent_usage_activity VALUES (?, ?, ?, ?, ?, ?, 'turn', ?)",
            params![agent_id, format!("turn:{session_id}:{turn_id}"), session_id, turn_id, provider, model, now_iso()],
        )?;
        Ok(())
    }

    pub fn record_skill_load(&self, sample: &SkillLoadSample) -> Result<()> {
        let key = serde_json::to_string(&[&sample.session_id, &sample.item_id, &sample.skill])
            .map_err(|e| DbError::Message(e.to_string()))?;
        self.db.connection().execute(
            "INSERT OR IGNORE INTO agent_usage_skill_loads VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                sample.agent_id,
                key,
                sample.session_id,
                sample.turn_id,
                sample.provider,
                sample.model,
                sample.skill,
                sample.tokens,
                sample.cost,
                sample.occurred_at
            ],
        )?;
        Ok(())
    }

    pub fn read_turn(&self, agent_id: &str, turn_id: &str, since: &str) -> Result<Vec<TurnModelUsage>> {
        let mut statement = self.db.connection().prepare(
            "SELECT provider, model, tokens_json FROM agent_usage_records WHERE agent_id = ? AND occurred_at >= ? AND turn_id = ?",
        )?;
        let rows: Vec<(String, String, String)> = statement
            .query_map(params![agent_id, since, turn_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<_, _>>()?;
        let mut models: Vec<TurnModelUsage> = Vec::new();
        for (provider, model, json) in rows {
            let tokens = decode_usage_tokens(&json)?;
            let at = match models.iter().position(|m| m.provider == provider && m.model == model) {
                Some(at) => at,
                None => {
                    let zero = Some(0);
                    models.push(TurnModelUsage {
                        provider,
                        model,
                        tokens: UsageTokens { uncached_input: zero, cached_input: zero, cache_creation: zero, output: zero },
                    });
                    models.len() - 1
                }
            };
            let total = &mut models[at].tokens;
            total.uncached_input = add(total.uncached_input, tokens.uncached_input);
            total.cached_input = add(total.cached_input, tokens.cached_input);
            total.cache_creation = add(total.cache_creation, tokens.cache_creation);
            total.output = add(total.output, tokens.output);
        }
        Ok(models)
    }
}

/// One `UsageSample` as TypeScript sends it (`digest` and `reported_basis` are computed there).
pub struct UsageSampleInput {
    pub agent_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub provider: String,
    pub model: String,
    pub counter_id: String,
    pub tokens: UsageTokens,
    pub baseline: bool,
    pub reported_cost: Option<f64>,
    pub occurred_at: Option<String>,
    pub last_request_input_tokens: Option<f64>,
    pub smallest_request_input_tokens: Option<f64>,
    pub previous_tokens: Option<UsageTokens>,
    pub cost_counter_id: Option<String>,
    pub zero_cost_unpriced: bool,
    pub digest: String,
    pub reported_basis: String,
}

fn tokens_text(t: &UsageTokens, reported_cost: Option<Option<f64>>) -> String {
    let n = |v: Option<i64>| v.map_or("null".to_string(), |v| v.to_string());
    let mut text = format!(
        "{{\"uncachedInput\":{},\"cachedInput\":{},\"cacheCreation\":{},\"output\":{}",
        n(t.uncached_input),
        n(t.cached_input),
        n(t.cache_creation),
        n(t.output)
    );
    if let Some(cost) = reported_cost {
        text.push_str(&format!(",\"reportedCost\":{}", cost.map_or("null".to_string(), js_float)));
    }
    text.push('}');
    text
}

/// JS `String(number)` for the reported costs we store.
fn js_float(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e21 { format!("{}", v as i64) } else { serde_json::to_string(&v).unwrap_or_default() }
}

fn price_tokens(t: &UsageTokens) -> PriceTokens {
    let f = |v: Option<i64>| v.map(|v| v as f64);
    PriceTokens { uncached_input: f(t.uncached_input), cached_input: f(t.cached_input), cache_creation: f(t.cache_creation), output: f(t.output) }
}

impl AgentUsage<'_> {
    fn checkpoint(&self, agent_id: &str, counter_id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .connection()
            .query_row("SELECT tokens_json FROM agent_usage_checkpoints WHERE agent_id = ? AND counter_id = ?", params![agent_id, counter_id], |r| r.get(0))
            .optional()?)
    }

    /// `AgentUsage.record`: one command (`analytics:<agent>:<digest>`), one event, checkpoint + record in one transaction.
    pub fn record(&self, s: &UsageSampleInput) -> Result<()> {
        let command = format!("analytics:{}:{}", s.agent_id, s.digest);
        let payload = serde_json::json!({ "digest": s.digest }).to_string();
        self.db.dispatch(
            &command,
            &[EventInput {
                aggregate_type: "agent-usage".into(),
                aggregate_id: s.agent_id.clone(),
                event_type: "usage.recorded".into(),
                payload_json: payload,
                occurred_at: None,
            }],
            |db, _| {
                let conn = db.connection();
                let previous = self.checkpoint(&s.agent_id, &s.counter_id)?;
                let cost_checkpoint = match &s.cost_counter_id {
                    Some(counter) => self.checkpoint(&s.agent_id, counter)?,
                    None => previous.clone(),
                };
                let previous_cost: Option<f64> = cost_checkpoint
                    .and_then(|text| parse_stored(&text).ok())
                    .and_then(|v| v.get("reportedCost").and_then(Value::as_f64));
                let reported_cost = match s.reported_cost {
                    None => previous_cost,
                    Some(r) => Some(r.max(previous_cost.unwrap_or(0.0))),
                };
                let before: Option<UsageTokens> = match &previous {
                    Some(text) => Some(decode_usage_tokens(text)?),
                    None if s.baseline => None,
                    None => s.previous_tokens.clone(),
                };
                let pick = |t: &UsageTokens, i: usize| [t.uncached_input, t.cached_input, t.cache_creation, t.output][i];
                let mut next = [s.tokens.uncached_input, s.tokens.cached_input, s.tokens.cache_creation, s.tokens.output];
                let mut delta_values = next;
                for i in 0..4 {
                    let current = pick(&s.tokens, i);
                    let prior: Option<Option<i64>> = before.as_ref().map(|b| pick(b, i));
                    delta_values[i] = match (current, prior) {
                        (None, _) | (_, Some(None)) => None,
                        (Some(c), None) => Some(c),
                        (Some(c), Some(Some(p))) => Some((c - p).max(0)),
                    };
                    if let Some(Some(p)) = prior {
                        next[i] = Some(current.map_or(p, |c| c.max(p)));
                    }
                }
                let tokens = UsageTokens { uncached_input: next[0], cached_input: next[1], cache_creation: next[2], output: next[3] };
                let delta = UsageTokens { uncached_input: delta_values[0], cached_input: delta_values[1], cache_creation: delta_values[2], output: delta_values[3] };
                let checkpoint_text = if s.cost_counter_id.is_some() { tokens_text(&tokens, None) } else { tokens_text(&tokens, Some(reported_cost)) };
                let upsert = "INSERT INTO agent_usage_checkpoints VALUES (?, ?, ?) ON CONFLICT(agent_id, counter_id) DO UPDATE SET tokens_json = excluded.tokens_json";
                conn.execute(upsert, params![s.agent_id, s.counter_id, checkpoint_text])?;
                let cost_start_unknown = match (&s.cost_counter_id, s.reported_cost, previous_cost) {
                    (Some(_), Some(_), None) => conn
                        .prepare("SELECT 1 FROM agent_usage_records WHERE agent_id = ? AND session_id = ? LIMIT 1")?
                        .exists(params![s.agent_id, s.session_id])?,
                    _ => false,
                };
                if let (Some(counter), Some(_)) = (&s.cost_counter_id, s.reported_cost) {
                    let text = format!("{{\"reportedCost\":{}}}", reported_cost.map_or("null".to_string(), js_float));
                    conn.execute(upsert, params![s.agent_id, counter, text])?;
                }
                if (before.is_none() && s.baseline) || s.turn_id == "baseline" {
                    return Ok(Value::Null);
                }
                let reported_delta = match s.reported_cost {
                    None => None,
                    Some(_) if cost_start_unknown => None,
                    Some(_) if s.cost_counter_id.is_none() && before.is_some() && previous_cost.is_none() => None,
                    Some(r) => Some((r - previous_cost.unwrap_or(0.0)).max(0.0)),
                };
                let reported = match reported_delta {
                    None => None,
                    Some(d) if s.zero_cost_unpriced && d == 0.0 => None,
                    Some(d) => Some((d, s.reported_basis.clone())),
                };
                let turn_at: Option<String> = conn
                    .query_row(
                        "SELECT occurred_at FROM agent_usage_activity WHERE agent_id = ? AND activity_id = ?",
                        params![s.agent_id, format!("turn:{}:{}", s.session_id, s.turn_id)],
                        |r| r.get(0),
                    )
                    .optional()?;
                let occurred_at = s.occurred_at.clone().or(turn_at).unwrap_or_else(now_iso);
                let (cost, basis) = match reported {
                    Some((c, b)) => (Some(c), Some(b)),
                    None => {
                        let e = estimate_usage_cost(
                            &s.provider,
                            &s.model,
                            &price_tokens(&delta),
                            s.last_request_input_tokens,
                            s.smallest_request_input_tokens,
                            &occurred_at,
                        );
                        (e.cost, e.basis)
                    }
                };
                conn.execute(
                    "INSERT INTO agent_usage_records VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![
                        s.agent_id,
                        s.digest,
                        s.session_id,
                        s.turn_id,
                        s.provider,
                        s.model,
                        occurred_at,
                        tokens_text(&delta, None),
                        cost,
                        basis,
                        now_iso()
                    ],
                )?;
                Ok(Value::Null)
            },
        )?;
        Ok(())
    }

    /// `AgentUsage.readTurnTotals`: `(tokens, cachedInput, costUsd)` or `None` when the turn has no records.
    pub fn read_turn_totals(&self, agent_id: &str, turn_id: &str, since: &str) -> Result<Option<(i64, i64, Option<f64>)>> {
        let mut statement = self.db.connection().prepare(
            "SELECT provider, model, occurred_at, tokens_json, estimated_cost_usd FROM agent_usage_records WHERE agent_id = ? AND occurred_at >= ? AND turn_id = ?",
        )?;
        let rows: Vec<(String, String, String, String, Option<f64>)> = statement
            .query_map(params![agent_id, since, turn_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<std::result::Result<_, _>>()?;
        if rows.is_empty() {
            return Ok(None);
        }
        let (mut tokens, mut cached, mut cost) = (0i64, 0i64, Some(0.0f64));
        for (provider, model, occurred_at, json, stored_cost) in rows {
            let counts = decode_usage_tokens(&json)?;
            tokens += [counts.uncached_input, counts.cached_input, counts.cache_creation, counts.output].iter().map(|v| v.unwrap_or(0)).sum::<i64>();
            cached += counts.cached_input.unwrap_or(0);
            let row_cost = stored_cost.or_else(|| estimate_usage_cost(&provider, &model, &price_tokens(&counts), None, None, &occurred_at).cost);
            cost = match (cost, row_cost) {
                (Some(total), Some(c)) => Some(total + c),
                _ => None,
            };
        }
        Ok(Some((tokens, cached, cost)))
    }

    /// `recordUsageMessage`'s statement (the caller has already decided the message counts).
    #[allow(clippy::too_many_arguments)] // the columns of one row
    pub fn record_usage_message(&self, agent_id: &str, message_id: &str, turn_id: &str, provider: &str, model: &str, kind: &str, created_at: &str) -> Result<()> {
        self.db.connection().execute(
            "INSERT OR IGNORE INTO agent_usage_activity
    SELECT ?, ?, '', ?, ?, ?, ?, ? WHERE ? >= (SELECT applied_at FROM schema_migrations WHERE version = 15)",
            params![agent_id, format!("message:{message_id}"), turn_id, provider, model, kind, created_at, created_at],
        )?;
        Ok(())
    }
}
