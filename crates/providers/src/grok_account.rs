//! The account, the usage limits and the steering of Grok, over its own ACP extension methods. Port of `grokAccount`,
//! `grokRateLimits` and `steer` of `src/backend/grok-client.ts`.

use crate::kimi::js_number;
use codebot_runtime::js_text::utf16_len;
use serde_json::{Map, Value, json};

pub const ACCOUNT_METHOD: &str = "_x.ai/auth/info";
pub const LIMITS_METHOD: &str = "_x.ai/billing";
pub const STEER_METHOD: &str = "_x.ai/interject";

/// `INPUT_LIMITS.email`.
const EMAIL_LIMIT: usize = 254;
const WEEK_MINUTES: i64 = 10_080;

/// `grokAccount(value)`: `{email}`.
pub fn account(answer: &Value) -> Value {
    let email = answer.get("email").and_then(Value::as_str).filter(|email| !email.is_empty() && utf16_len(email) <= EMAIL_LIMIT);
    json!({ "email": email })
}

/// `steer(connection, message)`: the request (`method`, `params`) that adds a message to the running turn.
pub fn steer_request(session_id: &str, message_id: Option<&str>, blocks: &Value) -> (&'static str, Value) {
    let blocks = blocks.as_array().map(Vec::as_slice).unwrap_or_default();
    let kind = |block: &&Value, kind: &str| block.get("type").and_then(Value::as_str) == Some(kind);
    let texts: Vec<&str> =
        blocks.iter().filter(|block| kind(block, "text")).filter_map(|block| block.get("text").and_then(Value::as_str)).collect();
    let text = texts.join("\n\n");
    let mut content = vec![json!({ "type": "text", "text": text })];
    content.extend(blocks.iter().filter(|block| kind(block, "image")).cloned());
    let mut params = Map::from_iter([("sessionId".to_string(), json!(session_id)), ("text".to_string(), json!(text))]);
    if let Some(id) = message_id.filter(|id| !id.is_empty()) {
        params.insert("interjectionId".into(), json!(id));
    }
    params.insert("content".into(), Value::Array(content));
    (STEER_METHOD, Value::Object(params))
}

/// `grokRateLimits(value)`: the answer of `account/rateLimits/read`.
pub fn rate_limits(answer: &Value) -> Value {
    let none = || json!({ "rateLimits": null, "rateLimitsByLimitId": null });
    let config = answer.get("config").and_then(Value::as_object);
    let period = config.and_then(|config| config.get("currentPeriod")).and_then(Value::as_object);
    let (Some(config), Some(period)) = (config, period) else { return none() };
    let Some(used) = used_percent(config) else { return none() };
    let text = |key: &str| period.get(key).and_then(Value::as_str);
    let time = |key: &str| text(key).and_then(codebot_workflows::jsdate::parse_local);
    let end = time("end");
    let minutes = match (time("start"), end) {
        (Some(start), Some(end)) => js_number((end - start) as f64 / 60_000.0),
        _ if text("type").or_else(|| text("periodType")).is_some_and(|name| name.to_lowercase().contains("weekly")) => {
            json!(WEEK_MINUTES)
        }
        _ => Value::Null,
    };
    json!({
        "rateLimits": {
            "limitId": "grok",
            "primary": null,
            "secondary": {
                "usedPercent": js_number(used),
                "windowDurationMins": minutes,
                "resetsAt": end.map_or(Value::Null, |end| js_number(end as f64 / 1_000.0)),
            },
        },
        "rateLimitsByLimitId": null,
    })
}

/// `grokCreditUsagePercent(config)`; `None`: the answer has no usable number.
fn used_percent(config: &Map<String, Value>) -> Option<f64> {
    if let Some(percent) = config.get("creditUsagePercent") {
        return percent.as_f64().map(|percent| percent.clamp(0.0, 100.0));
    }
    let Some(limit) = cents(config, "monthlyLimit") else { return Some(0.0) };
    let limit = limit?;
    if limit == 0.0 {
        return Some(0.0);
    }
    let used = cents(config, "used").unwrap_or(Some(0.0))?;
    (limit > 0.0).then(|| (used / limit * 100.0).clamp(0.0, 100.0))
}

/// `grokCentValue(config, key)`: `None` without the field, `Some(None)` when it is no amount.
fn cents(config: &Map<String, Value>, key: &str) -> Option<Option<f64>> {
    let amount = config.get(key)?;
    Some(match amount.as_object() {
        Some(amount) => amount.get("val").map_or(Some(0.0), Value::as_f64),
        None => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(config: Value) -> Value {
        rate_limits(&json!({ "config": config }))["rateLimits"]["secondary"].clone()
    }

    #[test]
    fn the_account_has_the_email_of_the_answer() {
        assert_eq!(account(&json!({ "email": "a@example.com", "team": "x" })), json!({ "email": "a@example.com" }));
        assert_eq!(account(&json!({ "email": "" })), json!({ "email": null }));
        assert_eq!(account(&json!({ "email": "a".repeat(255) })), json!({ "email": null }));
        assert_eq!(account(&Value::Null), json!({ "email": null }));
    }

    #[test]
    fn the_limits_show_the_credit_use_of_the_period() {
        let week = json!({ "type": "USAGE_PERIOD_TYPE_WEEKLY", "start": "2026-12-20T00:00:00Z", "end": "2026-12-27T00:00:00Z" });
        assert_eq!(
            rate_limits(&json!({ "config": { "currentPeriod": week, "creditUsagePercent": 42.5 } })),
            json!({
                "rateLimits": {
                    "limitId": "grok",
                    "primary": null,
                    "secondary": { "usedPercent": 42.5, "windowDurationMins": 10080, "resetsAt": 1798329600 },
                },
                "rateLimitsByLimitId": null,
            })
        );
        let open = json!({ "periodType": "weekly" });
        assert_eq!(
            window(json!({ "currentPeriod": open, "creditUsagePercent": 140 })),
            json!({ "usedPercent": 100, "windowDurationMins": 10080, "resetsAt": null })
        );
        assert_eq!(window(json!({ "currentPeriod": {}, "creditUsagePercent": 3 }))["windowDurationMins"], Value::Null);
    }

    #[test]
    fn the_limits_come_from_the_amounts_when_there_is_no_percent() {
        let used = |config: Value| {
            let mut config = config;
            config["currentPeriod"] = json!({});
            window(config)["usedPercent"].clone()
        };
        assert_eq!(used(json!({ "monthlyLimit": { "val": 2000 }, "used": { "val": 500 } })), json!(25));
        assert_eq!(used(json!({ "monthlyLimit": { "val": 2000 } })), json!(0));
        assert_eq!(used(json!({ "monthlyLimit": {}, "used": { "val": 500 } })), json!(0));
        assert_eq!(used(json!({})), json!(0));
        for config in [
            json!({ "monthlyLimit": 2000 }),
            json!({ "monthlyLimit": { "val": -1 }, "used": { "val": 1 } }),
            json!({ "monthlyLimit": { "val": 2000 }, "used": { "val": "many" } }),
            json!({ "creditUsagePercent": "many" }),
        ] {
            assert_eq!(used(config.clone()), Value::Null, "{config}");
        }
        assert_eq!(rate_limits(&json!({ "config": { "creditUsagePercent": 3 } }))["rateLimits"], Value::Null, "no period");
    }

    #[test]
    fn a_message_for_the_running_turn_has_one_text_and_the_pictures() {
        let blocks = json!([
            { "type": "text", "text": "look" },
            { "type": "image", "data": "aGk=", "mimeType": "image/png" },
            { "type": "text", "text": "and this" },
            { "type": "resource_link", "uri": "file:///a", "name": "a" },
        ]);
        let (method, params) = steer_request("s1", Some("m1"), &blocks);
        assert_eq!(method, "_x.ai/interject");
        assert_eq!(
            params,
            json!({
                "sessionId": "s1",
                "text": "look\n\nand this",
                "interjectionId": "m1",
                "content": [{ "type": "text", "text": "look\n\nand this" }, { "type": "image", "data": "aGk=", "mimeType": "image/png" }],
            })
        );
        assert_eq!(steer_request("s1", None, &json!([])).1, json!({ "sessionId": "s1", "text": "", "content": [{ "type": "text", "text": "" }] }));
    }
}
