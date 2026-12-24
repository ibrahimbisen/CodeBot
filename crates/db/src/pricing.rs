//! Port of `src/backend/agent/usage-pricing.ts`: price table and `estimateUsageCost`. Pure.
//! COPY of `crates/runtime/src/usage_pricing.rs` (p4-runtime), so `codebot-db` needs no new dependency (no lock change).
//! When the two crates may depend on each other, keep one and delete the other.
//! Prices are USD per million tokens. The `basis` string is built like `JSON.stringify` (same key order, JS number text).

use serde::{Deserialize, Serialize};

const EFFECTIVE_DATE: &str = "2026-10-21";
const OPENAI: &str = "https://developers.openai.com/api/docs/pricing";
const CLAUDE: &str = "https://platform.claude.com/docs/en/about-claude/pricing";
const GROK: &str = "https://docs.x.ai/developers/pricing";
const GEMINI: &str = "https://ai.google.dev/gemini-api/docs/pricing";
const ANTIGRAVITY_VERIFIED: &str = "2026-10-28";
const CLAUDE_5_6_VERIFIED: &str = "2026-12-24";
const OPENAI_LONG: f64 = 272_001.0;
const GROK_LONG: f64 = 200_000.0;
const HAIKU_5_5_LONG: f64 = 100_001.0;

#[derive(Debug, Clone, Copy)]
struct Rates {
    input: f64,
    cached: f64,
    cache_write: Option<f64>,
    output: f64,
}

#[derive(Debug, Clone, Copy)]
struct Price {
    source: &'static str,
    verified: Option<&'static str>,
    short: Rates,
    long: Option<(f64, Rates)>,
    change: Option<(&'static str, Rates)>,
}

const fn rates(input: f64, cached: f64, cache_write: Option<f64>, output: f64) -> Rates {
    Rates { input, cached, cache_write, output }
}

fn openai(verified: Option<&'static str>, s: [f64; 4], l: [f64; 4]) -> Price {
    Price {
        source: OPENAI,
        verified,
        short: rates(s[0], s[1], Some(s[2]), s[3]),
        long: Some((OPENAI_LONG, rates(l[0], l[1], Some(l[2]), l[3]))),
        change: None,
    }
}

fn claude(input: f64, cached: f64, output: f64) -> Price {
    Price { source: CLAUDE, verified: None, short: rates(input, cached, Some(input * 2.0), output), long: None, change: None }
}

fn claude_5_6(input: f64, cached: f64, output: f64) -> Price {
    Price { verified: Some(CLAUDE_5_6_VERIFIED), ..claude(input, cached, output) }
}

fn antigravity_claude(input: f64, cached: f64, output: f64) -> Price {
    Price { source: CLAUDE, verified: Some(ANTIGRAVITY_VERIFIED), short: rates(input, cached, None, output), long: None, change: None }
}

fn grok(s: [f64; 3], l: [f64; 3]) -> Price {
    Price {
        source: GROK,
        verified: None,
        short: rates(s[0], s[1], None, s[2]),
        long: Some((GROK_LONG, rates(l[0], l[1], None, l[2]))),
        change: None,
    }
}

fn gemini(verified: &'static str, s: [f64; 3], change: Option<(&'static str, [f64; 3])>) -> Price {
    Price {
        source: GEMINI,
        verified: Some(verified),
        short: rates(s[0], s[1], None, s[2]),
        long: None,
        change: change.map(|(on, c)| (on, rates(c[0], c[1], None, c[2]))),
    }
}

fn lookup(key: &str) -> Option<Price> {
    Some(match key {
        "codex:gpt-6-astra" => openai(None, [10.0, 1.0, 12.5, 50.0], [20.0, 2.0, 25.0, 75.0]),
        "codex:gpt-6.2-astra" => openai(Some("2026-11-17"), [8.0, 0.4, 10.0, 40.0], [16.0, 0.8, 20.0, 60.0]),
        "codex:gpt-6.2-sol" => openai(Some("2026-11-17"), [2.0, 0.1, 2.5, 10.0], [4.0, 0.2, 5.0, 15.0]),
        "codex:gpt-6.1-sol" => openai(None, [2.0, 0.1, 2.5, 10.0], [4.0, 0.2, 5.0, 15.0]),
        "codex:gpt-6.1-terra" => openai(None, [1.0, 0.05, 1.25, 5.0], [2.0, 0.1, 2.5, 7.5]),
        "codex:gpt-6-sol" => openai(None, [2.0, 0.2, 2.5, 10.0], [4.0, 0.4, 5.0, 15.0]),
        "codex:gpt-6-luna" => openai(None, [0.1, 0.01, 0.125, 0.5], [0.2, 0.02, 0.25, 0.75]),
        "codex:gpt-5.6-sol" => openai(None, [4.0, 0.4, 5.0, 20.0], [8.0, 0.8, 10.0, 30.0]),
        "codex:gpt-5.6-terra" => openai(None, [2.0, 0.2, 2.5, 12.0], [4.0, 0.4, 5.0, 18.0]),
        "codex:gpt-5.6-luna" => openai(None, [0.2, 0.02, 0.25, 1.2], [0.4, 0.04, 0.5, 1.8]),
        "codex:gpt-5.5" => openai(None, [5.0, 0.5, 5.0, 30.0], [10.0, 1.0, 10.0, 45.0]),
        "grok:grok-4.6" => grok([2.0, 0.5, 6.0], [4.0, 1.0, 12.0]),
        "grok:grok-build-0.1" => grok([1.0, 0.2, 2.0], [2.0, 0.4, 4.0]),
        "claude:claude-fable-5-2" => claude_5_6(8.0, 0.2, 40.0),
        "claude:claude-fable-5-1" => claude(10.0, 0.25, 50.0),
        "claude:claude-fable-5" => claude(10.0, 1.0, 50.0),
        "claude:claude-opus-5-6" => claude_5_6(4.0, 0.2, 20.0),
        "claude:claude-opus-5-5" => claude(4.0, 0.2, 20.0),
        "claude:claude-opus-5" => claude(5.0, 0.5, 25.0),
        "claude:claude-opus-4-8" => claude(5.0, 0.5, 25.0),
        "claude:claude-opus-4-7" => claude(5.0, 0.5, 25.0),
        "claude:claude-opus-4-6" => claude(5.0, 0.5, 25.0),
        "claude:claude-sonnet-5-6" => claude_5_6(2.0, 0.1, 10.0),
        "claude:claude-sonnet-5-5" => claude(2.0, 0.1, 10.0),
        "claude:claude-sonnet-5" => claude(2.0, 0.2, 10.0),
        "claude:claude-sonnet-4-6" => claude(3.0, 0.3, 15.0),
        "claude:claude-haiku-5-5" => Price {
            source: CLAUDE,
            verified: None,
            short: rates(0.1, 0.01, Some(0.2), 0.5),
            long: Some((HAIKU_5_5_LONG, rates(0.5, 0.05, Some(1.0), 2.5))),
            change: None,
        },
        "claude:claude-haiku-4-5" => claude(1.0, 0.1, 5.0),
        "antigravity:gemini-4-argon" => gemini(ANTIGRAVITY_VERIFIED, [2.0, 0.1, 10.0], Some(("2026-12-01", [4.0, 0.2, 20.0]))),
        "antigravity:gemini-4-hydrogen" => gemini("2026-11-18", [1.5, 0.075, 7.5], None),
        "antigravity:gemini-4-neon" => gemini("2026-11-22", [3.0, 0.15, 15.0], None),
        "antigravity:gemini-3.8-flash" => gemini(ANTIGRAVITY_VERIFIED, [0.75, 0.075, 3.75], Some(("2027-01-01", [1.5, 0.15, 7.5]))),
        "antigravity:claude-opus-5-5" => antigravity_claude(4.0, 0.2, 20.0),
        "antigravity:claude-sonnet-5-5" => antigravity_claude(2.0, 0.1, 10.0),
        _ => return None,
    })
}

fn price_of(provider: &str, model: &str) -> Option<Price> {
    let name = if provider == "claude" { model.strip_suffix("[1m]").unwrap_or(model) } else { model };
    if let Some(price) = lookup(&format!("{provider}:{name}")) {
        return Some(price);
    }
    if provider != "antigravity" {
        return None;
    }
    for effort in ["-minimal", "-low", "-medium", "-high"] {
        if let Some(base) = model.strip_suffix(effort) {
            return lookup(&format!("{provider}:{base}"));
        }
    }
    None
}

pub fn input_price(provider: &str, model: &str) -> Option<f64> {
    price_of(provider, model).map(|p| p.short.input)
}

/// `UsageTokens`: a field is `None` when the provider did not report it.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct UsageTokens {
    #[serde(rename = "uncachedInput")]
    pub uncached_input: Option<f64>,
    #[serde(rename = "cachedInput")]
    pub cached_input: Option<f64>,
    #[serde(rename = "cacheCreation")]
    pub cache_creation: Option<f64>,
    pub output: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageCost {
    pub cost: Option<f64>,
    pub basis: Option<String>,
}

/// JS number to text (`String(n)`) for the values that appear in prices.
fn js_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e21 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

fn json_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

/// `occurred_at` is an ISO date text; the TS code compares it as a string with the change date.
pub fn estimate_usage_cost(
    provider: &str,
    model: &str,
    tokens: &UsageTokens,
    last_request_input_tokens: Option<f64>,
    smallest_request_input_tokens: Option<f64>,
    occurred_at: &str,
) -> UsageCost {
    let none = UsageCost { cost: None, basis: None };
    let (Some(price), Some(uncached), Some(cached), Some(creation), Some(output)) =
        (price_of(provider, model), tokens.uncached_input, tokens.cached_input, tokens.cache_creation, tokens.output)
    else {
        return none;
    };
    let input = uncached + cached + creation;
    let context: Option<&str> = match price.long {
        None => Some("short"),
        Some((from, _)) if input < from => Some("short"),
        Some((from, _)) => {
            if Some(input) == last_request_input_tokens || smallest_request_input_tokens.is_some_and(|s| s >= from) {
                Some("long")
            } else {
                None
            }
        }
    };
    let changed = price.change.filter(|(on, _)| occurred_at >= *on);
    let (rates, effective_change) = match context {
        Some("short") => match changed {
            Some((on, r)) => (r, Some(on)),
            None => (price.short, None),
        },
        Some(_) => match price.long {
            Some((_, r)) => (r, None),
            None => return none,
        },
        None => return none,
    };
    if creation != 0.0 && rates.cache_write.is_none() {
        return none;
    }
    let cost = (uncached * rates.input + cached * rates.cached + creation * rates.cache_write.unwrap_or(0.0) + output * rates.output) / 1_000_000.0;
    let date = effective_change.or(price.verified).unwrap_or(EFFECTIVE_DATE);
    let mut basis = format!(
        "{{\"effectiveDate\":{},\"model\":{},\"context\":{},\"input\":{},\"cached\":{}",
        json_string(date),
        json_string(model),
        json_string(context.unwrap_or("short")),
        js_number(rates.input),
        js_number(rates.cached)
    );
    if let Some(write) = rates.cache_write {
        basis.push_str(&format!(",\"cacheWrite\":{}", js_number(write)));
    }
    basis.push_str(&format!(",\"output\":{},\"source\":{}}}", js_number(rates.output), json_string(price.source)));
    UsageCost { cost: Some(cost), basis: Some(basis) }
}
