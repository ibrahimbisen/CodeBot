//! Owner: RT-WIRE3-B. `agent:get-analytics` (`AgentService.getAnalytics`: `AgentUsage.read`) and the usage report
//! (`readUsageReport` of `src/backend/database/usage-report.ts`) that `AgentUsage.readHost` (`host:get-analytics`)
//! reads, with the input parsers of `packages/contracts/src/ipc-agent-analytics.ts` and `ipc-host-analytics.ts`.
//!
//! The report is read on the agent thread from the app database (`agent_usage_records`, `agent_usage_activity`,
//! `agent_usage_skill_loads`), with the same SQL as TypeScript, so the rows come in the same order. Dates in the
//! report's time zone come from `jiff` (TypeScript: `Intl.DateTimeFormat("en-CA", { timeZone })`).
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::request::scoped_payload;
use codebot_bridge::server::Registry;
use codebot_db::pricing::{UsageTokens as PricedTokens, estimate_usage_cost};
use codebot_db::usage::{AgentUsage, UsageTokens, decode_usage_tokens};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const GET_ANALYTICS: &str = "agent:get-analytics";

pub const GET_USAGE: &str = "agent:get-usage";

/// GAPS2: `host:get-analytics`.
pub const GET_HOST_ANALYTICS: &str = "host:get-analytics";
pub const METHODS: &[&str] = &[GET_ANALYTICS, GET_USAGE, GET_HOST_ANALYTICS];

/// `WORKFLOWS_USAGE_ID`: the usage of the workflows (no agent).
pub const WORKFLOWS_USAGE_ID: &str = "codebot:workflows";

const DAY_MS: i64 = 86_400_000;
const TOKEN_KEYS: [&str; 4] = ["uncachedInput", "cachedInput", "cacheCreation", "output"];

/// `HostAnalyticsInput` (`AgentAnalyticsInput` when `agent_id` is set).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyticsInput {
    pub start_date: String,
    pub end_date: String,
    pub time_zone: String,
    pub agent_id: Option<String>,
}

impl AnalyticsInput {
    fn to_json(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("startDate".into(), json!(self.start_date));
        map.insert("endDate".into(), json!(self.end_date));
        map.insert("timeZone".into(), json!(self.time_zone));
        if let Some(agent_id) = &self.agent_id {
            map.insert("agentId".into(), json!(agent_id));
        }
        map
    }
}

fn input_error(message: &str) -> AgentError {
    AgentError::invalid(message)
}

/// `dateValue`: a `YYYY-MM-DD` text that `new Date(value).toISOString()` gives back; its time (UTC midnight).
fn date_value(value: Option<&Value>) -> AgentResult<(String, i64)> {
    let invalid = || input_error("Invalid analytics date.");
    let text = value.and_then(Value::as_str).ok_or_else(invalid)?;
    let bytes = text.as_bytes();
    let shape = bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| if index == 4 || index == 7 { *byte == b'-' } else { byte.is_ascii_digit() });
    if !shape {
        return Err(invalid());
    }
    let number = |range: std::ops::Range<usize>| text[range].parse::<i16>().ok();
    let (Some(year), Some(month), Some(day)) = (number(0..4), number(5..7), number(8..10)) else { return Err(invalid()) };
    let month = i8::try_from(month).map_err(|_| invalid())?;
    let day = i8::try_from(day).map_err(|_| invalid())?;
    let date = jiff::civil::Date::new(year, month, day).map_err(|_| invalid())?;
    let time = date.to_zoned_datetime(jiff::tz::TimeZone::UTC).map_err(|_| invalid())?.timestamp().as_millisecond();
    Ok((text.to_owned(), time))
}

/// The time zone of `new Intl.DateTimeFormat("en", { timeZone })`, or none when it throws.
fn time_zone(name: &str) -> Option<jiff::tz::TimeZone> {
    if name.is_empty() {
        return None;
    }
    jiff::tz::TimeZone::get(name).ok()
}

/// `parseAnalyticsRange(value)`.
fn parse_range(value: &Value) -> AgentResult<AnalyticsInput> {
    let object = value.as_object().ok_or_else(|| input_error("Invalid analytics request."))?;
    let zone = object
        .get("timeZone")
        .and_then(Value::as_str)
        .filter(|zone| zone.encode_utf16().count() <= 100)
        .ok_or_else(|| input_error("Invalid analytics request."))?;
    let (start_date, start) = date_value(object.get("startDate"))?;
    let (end_date, end) = date_value(object.get("endDate"))?;
    if start_date > end_date || end - start > 366 * DAY_MS {
        return Err(input_error("Choose an analytics range of at most 367 days."));
    }
    if time_zone(zone).is_none() {
        return Err(input_error("Invalid analytics time zone."));
    }
    Ok(AnalyticsInput { start_date, end_date, time_zone: zone.to_owned(), agent_id: None })
}

/// `parseAgentAnalyticsInput(value)`.
pub fn parse_agent_analytics_input(value: &Value) -> AgentResult<AnalyticsInput> {
    let agent_id = value
        .get("agentId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.encode_utf16().count() <= 256)
        .filter(|_| value.is_object())
        .ok_or_else(|| input_error("Invalid analytics request."))?;
    Ok(AnalyticsInput { agent_id: Some(agent_id.to_owned()), ..parse_range(value)? })
}

/// `parseHostAnalyticsInput(value)`.
pub fn parse_host_analytics_input(value: &Value) -> AgentResult<AnalyticsInput> {
    let range = parse_range(value)?;
    match value.get("agentId") {
        None => Ok(range),
        Some(Value::String(id)) if !id.is_empty() && id.encode_utf16().count() <= 256 => {
            Ok(AnalyticsInput { agent_id: Some(id.clone()), ..range })
        }
        Some(_) => Err(input_error("Invalid analytics agent filter.")),
    }
}

/// `new Date(ms).toISOString()`.
fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|time| time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

/// `Date.parse(text)` of a stored ISO time.
fn parse_time(text: &str) -> Option<i64> {
    text.parse::<jiff::Timestamp>().ok().map(|time| time.as_millisecond())
}

/// A number as `JSON.stringify` writes it: an integral value has no fraction.
fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn optional_number(value: Option<f64>) -> Value {
    value.map_or(Value::Null, js_number)
}

#[derive(Default)]
struct Totals {
    tokens: [Option<i64>; 4],
    processed_tokens: i64,
    estimated_cost_usd: Option<f64>,
    user_messages: i64,
    assistant_messages: i64,
    unpriced_records: i64,
    incomplete_records: i64,
}

#[derive(Default)]
struct Bucket {
    values: Totals,
    sessions: HashSet<String>,
    turns: Vec<String>,
    turn_set: HashSet<String>,
    usage_turns: HashSet<String>,
}

impl Bucket {
    fn add_turn(&mut self, turn: &str) {
        if self.turn_set.insert(turn.to_owned()) {
            self.turns.push(turn.to_owned());
        }
    }

    /// `finish(bucket)`: the totals with the counts of sessions and turns.
    fn finish(&self) -> Map<String, Value> {
        let values = &self.values;
        let mut map = Map::new();
        for (index, key) in TOKEN_KEYS.iter().enumerate() {
            map.insert((*key).into(), values.tokens[index].map_or(Value::Null, |count| json!(count)));
        }
        map.insert("processedTokens".into(), json!(values.processed_tokens));
        map.insert("estimatedCostUsd".into(), optional_number(values.estimated_cost_usd));
        map.insert("sessions".into(), json!(self.sessions.len()));
        map.insert("userMessages".into(), json!(values.user_messages));
        map.insert("assistantMessages".into(), json!(values.assistant_messages));
        map.insert("turns".into(), json!(self.turns.len()));
        let missing = self.turns.iter().filter(|turn| !self.usage_turns.contains(*turn)).count();
        map.insert("missingUsageTurns".into(), json!(missing));
        map.insert("unpricedRecords".into(), json!(values.unpriced_records));
        map.insert("incompleteRecords".into(), json!(values.incomplete_records));
        map
    }
}

struct ProviderDay {
    date: String,
    provider: String,
    processed_tokens: i64,
    cached_input: Option<i64>,
    estimated_cost_usd: Option<f64>,
}

/// One row of a usage table (the columns that the report reads).
struct UsageRow {
    agent_id: String,
    session_id: String,
    turn_id: String,
    provider: String,
    model: String,
    occurred_at: String,
    recorded_at: Option<String>,
    tokens_json: Option<String>,
    estimated_cost_usd: Option<f64>,
    kind: Option<String>,
    skill: Option<String>,
    tokens: Option<i64>,
}

fn database_error(error: impl std::fmt::Display) -> AgentError {
    AgentError::new(error.to_string())
}

/// `readRange(table)`: the rows of the range, `SELECT *` with the same filter and order as TypeScript.
fn read_range(
    db: &codebot_db::store::CodeBotDb,
    table: &str,
    agent_id: Option<&str>,
    start: &str,
    end: &str,
) -> AgentResult<Vec<UsageRow>> {
    let sql = match agent_id {
        Some(_) => format!("SELECT * FROM {table} WHERE agent_id = ? AND occurred_at >= ? AND occurred_at < ?"),
        None => format!("SELECT * FROM {table} WHERE occurred_at >= ? AND occurred_at < ?"),
    };
    let connection = db.connection();
    let mut statement = connection.prepare(&sql).map_err(database_error)?;
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    let column = |name: &str| names.iter().position(|known| known == name);
    let mut rows = match agent_id {
        Some(agent_id) => statement.query([agent_id, start, end]),
        None => statement.query([start, end]),
    }
    .map_err(database_error)?;
    let mut read = Vec::new();
    while let Some(row) = rows.next().map_err(database_error)? {
        let text = |name: &str| -> AgentResult<Option<String>> {
            column(name).map_or(Ok(None), |index| row.get::<_, Option<String>>(index).map_err(database_error))
        };
        read.push(UsageRow {
            agent_id: text("agent_id")?.unwrap_or_default(),
            session_id: text("session_id")?.unwrap_or_default(),
            turn_id: text("turn_id")?.unwrap_or_default(),
            provider: text("provider")?.unwrap_or_default(),
            model: text("model")?.unwrap_or_default(),
            occurred_at: text("occurred_at")?.unwrap_or_default(),
            recorded_at: text("recorded_at")?,
            tokens_json: text("tokens_json")?,
            estimated_cost_usd: column("estimated_cost_usd")
                .map_or(Ok(None), |index| row.get::<_, Option<f64>>(index))
                .map_err(database_error)?,
            kind: text("kind")?,
            skill: text("skill")?,
            tokens: column("tokens").map_or(Ok(None), |index| row.get::<_, Option<i64>>(index)).map_err(database_error)?,
        });
    }
    Ok(read)
}

/// `recordCost(row, tokens)`: the stored cost, else the list-price estimate.
fn record_cost(row: &UsageRow, tokens: &UsageTokens) -> Option<f64> {
    row.estimated_cost_usd.or_else(|| {
        let float = |count: Option<i64>| count.map(|count| count as f64);
        let priced = PricedTokens {
            uncached_input: float(tokens.uncached_input),
            cached_input: float(tokens.cached_input),
            cache_creation: float(tokens.cache_creation),
            output: float(tokens.output),
        };
        estimate_usage_cost(&row.provider, &row.model, &priced, None, None, &row.occurred_at).cost
    })
}

fn token_values(tokens: &UsageTokens) -> [Option<i64>; 4] {
    [tokens.uncached_input, tokens.cached_input, tokens.cache_creation, tokens.output]
}

/// `JSON.stringify(value)`: the key of a turn or a session.
fn key(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// `analyticsDates(timeZone)`: the date of a stored time in the report's time zone.
struct Dates {
    zone: jiff::tz::TimeZone,
    known: HashMap<i64, String>,
}

impl Dates {
    fn date_of(&mut self, occurred: &str) -> AgentResult<String> {
        let time = parse_time(occurred).ok_or_else(|| AgentError::new("Invalid time value"))?;
        if let Some(known) = self.known.get(&time) {
            return Ok(known.clone());
        }
        let date = jiff::Timestamp::from_millisecond(time)
            .map_err(|_| AgentError::new("Invalid time value"))?
            .to_zoned_datetime(self.zone.clone())
            .date();
        let text = format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day());
        self.known.insert(time, text.clone());
        Ok(text)
    }
}

/// The buckets of the report: 0 is the totals, then the days, the models and the agents in the order they are made.
struct Report {
    dates: Dates,
    buckets: Vec<Bucket>,
    days: Vec<(String, usize)>,
    day_index: HashMap<String, usize>,
    models: Vec<(String, String, usize)>,
    model_index: HashMap<(String, String), usize>,
    agents: Vec<(String, usize)>,
    agent_index: HashMap<String, usize>,
    provider_days: Vec<ProviderDay>,
    provider_day_index: HashMap<(String, String), usize>,
    updated_at: Option<String>,
}

impl Report {
    fn new(zone: jiff::tz::TimeZone, start: i64, end: i64) -> Self {
        let mut report = Self {
            dates: Dates { zone, known: HashMap::new() },
            buckets: vec![Bucket::default()],
            days: Vec::new(),
            day_index: HashMap::new(),
            models: Vec::new(),
            model_index: HashMap::new(),
            agents: Vec::new(),
            agent_index: HashMap::new(),
            provider_days: Vec::new(),
            provider_day_index: HashMap::new(),
            updated_at: None,
        };
        let mut time = start;
        while time <= end {
            let date = iso(time)[..10].to_owned();
            let bucket = report.bucket();
            report.day_index.insert(date.clone(), bucket);
            report.days.push((date, bucket));
            time += DAY_MS;
        }
        report
    }

    fn bucket(&mut self) -> usize {
        self.buckets.push(Bucket::default());
        self.buckets.len() - 1
    }

    /// `targets(row)`: the buckets of the row (none when its day is outside the range) and its provider day.
    fn targets(&mut self, row: &UsageRow) -> AgentResult<Option<([usize; 4], usize)>> {
        let date = self.dates.date_of(&row.occurred_at)?;
        let Some(&day) = self.day_index.get(&date) else { return Ok(None) };
        let updated = row.recorded_at.clone().unwrap_or_else(|| row.occurred_at.clone());
        if self.updated_at.as_ref().is_none_or(|known| updated > *known) {
            self.updated_at = Some(updated);
        }
        let model_key = (row.provider.clone(), row.model.clone());
        let model = match self.model_index.get(&model_key) {
            Some(&model) => model,
            None => {
                let bucket = self.bucket();
                self.models.push((row.provider.clone(), row.model.clone(), bucket));
                self.model_index.insert(model_key, bucket);
                bucket
            }
        };
        let agent = match self.agent_index.get(&row.agent_id) {
            Some(&agent) => agent,
            None => {
                let bucket = self.bucket();
                self.agents.push((row.agent_id.clone(), bucket));
                self.agent_index.insert(row.agent_id.clone(), bucket);
                bucket
            }
        };
        let cell_key = (date.clone(), row.provider.clone());
        let cell = match self.provider_day_index.get(&cell_key) {
            Some(&cell) => cell,
            None => {
                self.provider_days.push(ProviderDay {
                    date,
                    provider: row.provider.clone(),
                    processed_tokens: 0,
                    cached_input: None,
                    estimated_cost_usd: None,
                });
                self.provider_day_index.insert(cell_key, self.provider_days.len() - 1);
                self.provider_days.len() - 1
            }
        };
        Ok(Some(([0, day, model, agent], cell)))
    }
}

/// `readUsageReport(connection, raw)`: the `HostAnalytics` of the range.
pub fn read_usage_report(db: &codebot_db::store::CodeBotDb, raw: &Value) -> AgentResult<Map<String, Value>> {
    let input = parse_host_analytics_input(raw)?;
    let zone = time_zone(&input.time_zone).ok_or_else(|| input_error("Invalid analytics time zone."))?;
    let (_, start) = date_value(Some(&json!(input.start_date)))?;
    let (_, end) = date_value(Some(&json!(input.end_date)))?;
    let range_start = iso(start - DAY_MS);
    let range_end = iso(end + 2 * DAY_MS);
    let agent_filter = input.agent_id.as_deref();
    let shown: Option<HashSet<String>> = crate::reads::optional_agent_ids(raw.get("agentIds"))?.map(|ids| ids.into_iter().collect());
    let read = |table: &str| -> AgentResult<Vec<UsageRow>> {
        let mut rows = read_range(db, table, agent_filter, &range_start, &range_end)?;
        if let Some(shown) = &shown {
            rows.retain(|row| shown.contains(&row.agent_id));
        }
        Ok(rows)
    };
    let records = read("agent_usage_records")?;
    let activity = read("agent_usage_activity")?;
    let mut state = Report::new(zone, start, end);

    for row in &records {
        let tokens = decode_usage_tokens(row.tokens_json.as_deref().unwrap_or_default()).map_err(database_error)?;
        let Some((scope, cell)) = state.targets(row)? else { continue };
        let turn = key(&json!([row.agent_id, row.provider, row.session_id, row.turn_id]));
        let session = key(&json!([row.agent_id, row.provider, row.session_id]));
        let cost = record_cost(row, &tokens);
        let values = token_values(&tokens);
        let reported = values.iter().any(Option::is_some);
        let incomplete = values.iter().any(Option::is_none);
        for target in scope {
            let target = &mut state.buckets[target];
            if reported {
                target.usage_turns.insert(turn.clone());
            }
            target.sessions.insert(session.clone());
            for (index, value) in values.iter().enumerate() {
                if let Some(value) = value {
                    target.values.tokens[index] = Some(target.values.tokens[index].unwrap_or(0) + value);
                    target.values.processed_tokens += value;
                }
            }
            if incomplete {
                target.values.incomplete_records += 1;
            }
            match cost {
                Some(cost) => {
                    target.values.estimated_cost_usd = Some(target.values.estimated_cost_usd.unwrap_or(0.0) + cost);
                }
                None => target.values.unpriced_records += 1,
            }
        }
        let cell = &mut state.provider_days[cell];
        for value in values.iter().flatten() {
            cell.processed_tokens += value;
        }
        if let Some(cached) = tokens.cached_input {
            cell.cached_input = Some(cell.cached_input.unwrap_or(0) + cached);
        }
        if let Some(cost) = cost {
            cell.estimated_cost_usd = Some(cell.estimated_cost_usd.unwrap_or(0.0) + cost);
        }
    }
    for row in &activity {
        let scope: Vec<usize> = state.targets(row)?.map(|(scope, _)| scope.to_vec()).unwrap_or_default();
        match row.kind.as_deref() {
            Some("turn") => {
                let turn = key(&json!([row.agent_id, row.provider, row.session_id, row.turn_id]));
                let session = key(&json!([row.agent_id, row.provider, row.session_id]));
                for target in scope {
                    state.buckets[target].add_turn(&turn);
                    state.buckets[target].sessions.insert(session.clone());
                }
            }
            Some("user") => scope.into_iter().for_each(|target| state.buckets[target].values.user_messages += 1),
            _ => scope.into_iter().for_each(|target| state.buckets[target].values.assistant_messages += 1),
        }
    }
    let Report { buckets, days, day_index, models, agents, mut provider_days, updated_at, mut dates, .. } = state;
    let summary = buckets[0].finish();
    let total_tokens = buckets[0].values.processed_tokens;
    let share = |tokens: i64| if total_tokens != 0 { js_number(tokens as f64 / total_tokens as f64) } else { json!(0) };

    struct Skill {
        skill: String,
        loads: i64,
        tokens: i64,
        estimated_cost_usd: Option<f64>,
        agents: HashSet<String>,
    }
    let mut skills: Vec<Skill> = Vec::new();
    let mut skill_index: HashMap<String, usize> = HashMap::new();
    let mut skill_tokens: i64 = 0;
    for row in read("agent_usage_skill_loads")? {
        if !day_index.contains_key(&dates.date_of(&row.occurred_at)?) {
            continue;
        }
        let name = row.skill.clone().unwrap_or_default();
        let index = *skill_index.entry(name.clone()).or_insert_with(|| {
            skills.push(Skill { skill: name, loads: 0, tokens: 0, estimated_cost_usd: None, agents: HashSet::new() });
            skills.len() - 1
        });
        let entry = &mut skills[index];
        entry.loads += 1;
        let tokens = row.tokens.unwrap_or(0);
        entry.tokens += tokens;
        skill_tokens += tokens;
        let cost = row.tokens.and_then(|loaded| {
            record_cost(
                &row,
                &UsageTokens { uncached_input: Some(loaded), cached_input: Some(0), cache_creation: Some(0), output: Some(0) },
            )
        });
        if let Some(cost) = cost {
            entry.estimated_cost_usd = Some(entry.estimated_cost_usd.unwrap_or(0.0) + cost);
        }
        entry.agents.insert(row.agent_id.clone());
    }

    let collection_started_at = AgentUsage::new(db).collection_started_at().map_err(database_error)?;
    let mut report = input.to_json();
    report.insert("collectionStartedAt".into(), json!(collection_started_at));
    report.insert("updatedAt".into(), updated_at.map_or(Value::Null, Value::String));
    report.insert("totals".into(), Value::Object(summary));
    let daily = days
        .iter()
        .map(|(date, bucket)| {
            let mut day = Map::new();
            day.insert("date".into(), json!(date));
            day.extend(buckets[*bucket].finish());
            Value::Object(day)
        })
        .collect();
    report.insert("daily".into(), Value::Array(daily));
    let mut model_rows: Vec<(i64, Value)> = models
        .iter()
        .map(|(provider, model, bucket)| {
            let mut row = Map::new();
            row.insert("provider".into(), json!(provider));
            row.insert("model".into(), json!(model));
            row.extend(buckets[*bucket].finish());
            let tokens = buckets[*bucket].values.processed_tokens;
            row.insert("share".into(), share(tokens));
            (tokens, Value::Object(row))
        })
        .collect();
    model_rows.sort_by_key(|row| std::cmp::Reverse(row.0));
    report.insert("models".into(), Value::Array(model_rows.into_iter().map(|(_, row)| row).collect()));
    let mut agent_rows: Vec<(i64, String, Value)> = agents
        .iter()
        .map(|(agent_id, bucket)| {
            let mut row = Map::new();
            row.insert("agentId".into(), json!(agent_id));
            row.extend(buckets[*bucket].finish());
            let tokens = buckets[*bucket].values.processed_tokens;
            row.insert("share".into(), share(tokens));
            (tokens, agent_id.clone(), Value::Object(row))
        })
        .collect();
    agent_rows.sort_by(|left, right| {
        right.0.cmp(&left.0).then_with(|| crate::mailbox::collate::locale_compare(&left.1, &right.1))
    });
    report.insert("agents".into(), Value::Array(agent_rows.into_iter().map(|(_, _, row)| row).collect()));
    provider_days.sort_by(|left, right| {
        crate::mailbox::collate::locale_compare(&left.date, &right.date)
            .then_with(|| crate::mailbox::collate::locale_compare(&left.provider, &right.provider))
    });
    let provider_daily = provider_days
        .iter()
        .map(|cell| {
            json!({
                "date": cell.date,
                "provider": cell.provider,
                "processedTokens": cell.processed_tokens,
                "cachedInput": cell.cached_input,
                "estimatedCostUsd": optional_number(cell.estimated_cost_usd),
            })
        })
        .collect();
    report.insert("providerDaily".into(), Value::Array(provider_daily));
    skills.sort_by(|left, right| {
        right
            .tokens
            .cmp(&left.tokens)
            .then_with(|| right.loads.cmp(&left.loads))
            .then_with(|| crate::mailbox::collate::locale_compare(&left.skill, &right.skill))
    });
    let skill_rows = skills
        .iter()
        .map(|skill| {
            let share = if skill_tokens != 0 { js_number(skill.tokens as f64 / skill_tokens as f64) } else { json!(0) };
            json!({
                "skill": skill.skill,
                "loads": skill.loads,
                "tokens": skill.tokens,
                "estimatedCostUsd": optional_number(skill.estimated_cost_usd),
                "agents": skill.agents.len(),
                "share": share,
            })
        })
        .collect();
    report.insert("skills".into(), Value::Array(skill_rows));
    Ok(report)
}

/// `AgentUsage.read(raw)`: the report of one agent, without the host parts (`agents`, `providerDaily`, `skills`).
pub fn read_agent_report(db: &codebot_db::store::CodeBotDb, raw: &Value) -> AgentResult<Map<String, Value>> {
    let input = parse_agent_analytics_input(raw)?;
    let mut report = read_usage_report(db, &Value::Object(input.to_json()))?;
    for key in ["agents", "providerDaily", "skills"] {
        report.shift_remove(key);
    }
    if let Some(agent_id) = raw.get("agentId") {
        report.insert("agentId".into(), agent_id.clone());
    }
    Ok(report)
}

/// `AgentService.getAnalytics(input)`: an agent that the list does not show is `error.team.agentNotFound`.
pub fn get_analytics(host: &AgentHost, input: &AnalyticsInput) -> AgentResult<Value> {
    let agent_id = input.agent_id.as_deref().unwrap_or_default();
    if !crate::lifecycle::list_agents(host)?.iter().any(|agent| crate::store::agent::id(agent) == agent_id) {
        return Err(AgentError::text("error.team.agentNotFound"));
    }
    let raw = Value::Object(input.to_json());
    host.with_db(|db| read_agent_report(db, &raw))?.map(Value::Object)
}

/// `AgentService.getHostAnalytics(input)`: an agent filter that is neither the workflows id nor a listed agent is
/// `error.team.agentNotFound`. The report is read on the main thread (`readOnMain`; TS's worker is only a speed-up
/// and falls back to it).
pub fn get_host_analytics(host: &AgentHost, raw: &Value) -> AgentResult<Value> {
    let input = parse_host_analytics_input(raw)?;
    if let Some(agent_id) = input.agent_id.as_deref()
        && agent_id != WORKFLOWS_USAGE_ID
        && !crate::lifecycle::list_agents(host)?.iter().any(|agent| crate::store::agent::id(agent) == agent_id)
    {
        return Err(AgentError::text("error.team.agentNotFound"));
    }
    host.with_db(|db| read_usage_report(db, raw))?.map(Value::Object)
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    let host_analytics = Arc::clone(host);
    registry.register(GET_HOST_ANALYTICS, move |call| {
        let host = Arc::clone(&host_analytics);
        async move {
            host.remember(&call);
            let raw = scoped_payload(&call.params)?;
            parse_host_analytics_input(&raw)?;
            Ok(host.run(move |host| async move { get_host_analytics(&host, &raw) }).await??)
        }
    });
    let analytics_host = Arc::clone(host);
    registry.register(GET_ANALYTICS, move |call| {
        let host = Arc::clone(&analytics_host);
        async move {
            host.remember(&call);
            let input = parse_agent_analytics_input(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| async move { get_analytics(&host, &input) }).await??)
        }
    });
    // `agent:get-usage` (BOOT): `parseOptionalAgentId`, then `AgentService.getUsage(agentId)`.
    let usage_host = Arc::clone(host);
    registry.register(GET_USAGE, move |call| {
        let host = Arc::clone(&usage_host);
        async move {
            host.remember(&call);
            let payload = scoped_payload(&call.params)?;
            let agent_id = match &payload {
                Value::Null => None,
                other => Some(crate::request::agent_id(other)?),
            };
            Ok(codebot_app_services::AgentService::get_usage(&*host, agent_id.as_deref()).await?)
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_range_parser_refuses_as_typescript_does() {
        let parse = |value: Value| parse_agent_analytics_input(&value).map_err(|error| error.message);
        let good = json!({ "agentId": "a", "startDate": "2026-01-01", "endDate": "2026-01-31", "timeZone": "UTC" });
        assert_eq!(parse(good.clone()).unwrap().agent_id.as_deref(), Some("a"));
        let with = |key: &str, value: Value| {
            let mut changed = good.clone();
            changed[key] = value;
            parse(changed).unwrap_err()
        };
        assert_eq!(with("agentId", json!("")), "Invalid analytics request.");
        assert_eq!(with("startDate", json!("2026-02-30")), "Invalid analytics date.");
        assert_eq!(with("endDate", json!("2025-12-31")), "Choose an analytics range of at most 367 days.");
        assert_eq!(with("timeZone", json!("Nowhere/City")), "Invalid analytics time zone.");
        assert_eq!(with("timeZone", json!(5)), "Invalid analytics request.");
    }

    #[test]
    fn the_current_claude_models_have_the_same_price_in_both_tables() {
        let million = Some(1_000_000.0);
        let stored = PricedTokens { uncached_input: million, cached_input: million, cache_creation: million, output: million };
        let running = codebot_runtime::usage_pricing::UsageTokens {
            uncached_input: million,
            cached_input: million,
            cache_creation: million,
            output: million,
        };
        for (model, cost) in [
            (codebot_claude::agent::options::CLAUDE_NEW_AGENT_MODEL, 32.2),
            ("claude-opus-5-6[1m]", 32.2),
            ("claude-sonnet-5-6", 16.1),
            ("claude-fable-5-2", 64.2),
        ] {
            let now = "2026-12-24T00:00:00.000Z";
            let read = estimate_usage_cost("claude", model, &stored, None, None, now);
            let live = codebot_runtime::usage_pricing::estimate_usage_cost("claude", model, &running, None, None, now);
            assert!((read.cost.unwrap() - cost).abs() < 1e-9, "{model}");
            assert_eq!((read.cost, read.basis), (live.cost, live.basis), "{model}");
        }
    }
}
