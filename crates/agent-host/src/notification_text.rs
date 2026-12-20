//! The texts of the desktop notifications: the `notification.*` catalog of `packages/i18n/src/messages/en/notification.ts`
//! and how TypeScript picks the language for it.
//!
//! TypeScript: `LanguageService.locale` is `resolveLocale(preference.language, systemLocale)`; `translateFor(locale)`
//! gives the catalog of that locale (`createTranslate`: `{name}` values, and plural messages with `one`/`other`...
//! chosen by `Intl.PluralRules`). `TRANSLATED_LOCALES` is `["en"]`, so every language resolves to `en` today; the
//! catalogs here follow the same shape, so a second language is one more table and one more entry of
//! [`TRANSLATED_LOCALES`]. The tests compare every entry with the TypeScript catalog file.
use std::collections::HashMap;

/// `TRANSLATED_LOCALES` of `packages/i18n/src/locale.ts`.
pub const TRANSLATED_LOCALES: [&str; 1] = ["en"];

/// `resolveLocale(language, systemLocale)`.
pub fn resolve_locale(language: &str, system_locale: &str) -> &'static str {
    let translated = |tag: &str| TRANSLATED_LOCALES.iter().copied().find(|locale| *locale == tag);
    if language != "system" {
        return translated(language).unwrap_or("en");
    }
    let subtag = system_locale.split('-').next().unwrap_or_default().to_lowercase();
    translated(&subtag).unwrap_or("en")
}

/// One message: a text, or the forms of a plural message (`PluralMessage`).
#[derive(Debug, Clone, Copy)]
pub enum Message {
    Text(&'static str),
    Plural { one: &'static str, other: &'static str },
}

/// The English catalog, the keys the notifications use.
pub const EN: &[(&str, Message)] = &[
    ("notification.needsInput", Message::Text("Needs your input.")),
    ("notification.needsApproval", Message::Text("Needs your approval.")),
    ("notification.needsBrowserStep", Message::Text("Needs you to finish a step in the browser.")),
    ("notification.waitsForSignIn", Message::Text("Waits for {provider} sign-in.")),
    ("notification.workflowApproval", Message::Text("A step waits for your approval.")),
    ("notification.workflowOutput", Message::Text("A workflow has a new result.")),
    ("notification.needsApprovalFor", Message::Text("Needs your approval: {action}")),
    ("notification.finished", Message::Text("Finished working.")),
    ("notification.failed", Message::Text("Stopped with an error.")),
    ("notification.subagentFailed", Message::Text("A subagent stopped with an error.")),
    ("notification.subagentFailedFor", Message::Text("A subagent stopped with an error: {task}")),
    ("notification.channelTitle", Message::Text("{agent} in {channel}")),
    ("notification.onServer", Message::Text("{server}: {title}")),
    ("notification.channelMessage", Message::Text("Sent a message.")),
    ("notification.newMessage", Message::Text("New message")),
    ("notification.sentMessages", Message::Text("Sent {count} messages.")),
    (
        "notification.andMoreMessages",
        Message::Plural { one: "{text} (and {count} more message)", other: "{text} (and {count} more messages)" },
    ),
    ("notification.leftover.title", Message::Text("{provider}: use it or lose it")),
    ("notification.leftover.reminder", Message::Text("You have {left}% left on your own account. It resets {reset}.")),
    ("notification.leftover.reminderNoReset", Message::Text("You have {left}% left on your own account.")),
    ("notification.leftover.jobAsk", Message::Text("\u{201c}{job}\u{201d} can run now on your own account. Open Usage to start it.")),
    ("notification.leftover.jobStarted", Message::Text("Started \u{201c}{job}\u{201d} on your own account. {left}% is left.")),
    ("notification.leftover.resetToday", Message::Text("today at {time}")),
    ("notification.leftover.resetTomorrow", Message::Text("tomorrow at {time}")),
    ("notification.leftover.resetLater", Message::Text("on {day}")),
    ("notification.usageLimit.title", Message::Text("{provider} account reached its limit")),
    (
        "notification.usageLimit.body",
        Message::Plural {
            one: "{count} agent waits. CodeBot will try again later.",
            other: "{count} agents wait. CodeBot will try again later.",
        },
    ),
    (
        "notification.usageLimit.bodyResets",
        Message::Plural { one: "{count} agent waits. Resets {reset}.", other: "{count} agents wait. Resets {reset}." },
    ),
];

/// A value of a `{name}` placeholder.
#[derive(Debug, Clone)]
pub enum Param {
    Text(String),
    Number(i64),
}

impl From<&str> for Param {
    fn from(value: &str) -> Self {
        Param::Text(value.to_owned())
    }
}
impl From<String> for Param {
    fn from(value: String) -> Self {
        Param::Text(value)
    }
}
impl From<&String> for Param {
    fn from(value: &String) -> Self {
        Param::Text(value.clone())
    }
}
impl From<i64> for Param {
    fn from(value: i64) -> Self {
        Param::Number(value)
    }
}

/// `translateFor(locale)` of one locale.
#[derive(Debug, Clone, Copy)]
pub struct Translator {
    locale: &'static str,
}

impl Translator {
    pub fn for_locale(locale: &str) -> Self {
        Self { locale: resolve_locale(locale, "") }
    }

    /// `Translator` of the language preference (`LanguageService.translate`).
    pub fn for_language(language: &str, system_locale: &str) -> Self {
        Self { locale: resolve_locale(language, system_locale) }
    }

    pub fn locale(&self) -> &'static str {
        self.locale
    }

    /// `translate(key, params)`: `{name}` is replaced by its value (an unknown name stays as written); a plural
    /// message takes the form of `count`. An unknown key gives the key.
    pub fn t(&self, key: &str, params: &[(&str, Param)]) -> String {
        let Some((_, message)) = EN.iter().find(|(name, _)| *name == key) else { return key.to_owned() };
        let values: HashMap<&str, &Param> = params.iter().map(|(name, value)| (*name, value)).collect();
        let template = match *message {
            Message::Text(text) => text,
            Message::Plural { one, other } => {
                let count = match values.get("count") {
                    Some(Param::Number(count)) => *count,
                    _ => 0,
                };
                if count.abs() == 1 { one } else { other }
            }
        };
        interpolate(template, &values)
    }
}

/// `text.replace(/\{(\w+)\}/g, ...)`: one pass, so a value is never read again as a placeholder.
fn interpolate(template: &str, values: &HashMap<&str, &Param>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        match tail.find('}') {
            Some(end) if !tail[..end].is_empty() && tail[..end].chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
                match values.get(&tail[..end]) {
                    Some(Param::Text(text)) => out.push_str(text),
                    Some(Param::Number(number)) => out.push_str(&number.to_string()),
                    None => out.push_str(&rest[start..start + end + 2]),
                }
                rest = &tail[end + 1..];
            }
            _ => {
                out.push('{');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `agentProviderName(provider)` (`displayName` of the provider table in `packages/contracts/src/agent-providers.ts`).
pub fn provider_name(provider: &str) -> &str {
    PROVIDER_NAMES.iter().find(|(id, _)| *id == provider).map_or(provider, |(_, name)| *name)
}

pub const PROVIDER_NAMES: [(&str, &str); 18] = [
    ("codex", "ChatGPT"),
    ("claude", "Claude"),
    ("grok", "Grok"),
    ("opencode", "OpenCode"),
    ("antigravity", "Gemini"),
    ("cursor", "Cursor"),
    ("cline", "Cline"),
    ("kimi", "Kimi"),
    ("devin", "Devin"),
    ("copilot", "GitHub Copilot"),
    ("mistral", "Mistral"),
    ("pi", "Pi"),
    ("muse", "Muse"),
    ("inception", "Inception"),
    ("deepseek", "DeepSeek"),
    ("openrouter", "OpenRouter"),
    ("hermes", "Hermes"),
    ("acp", "Custom agent"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_is_the_text_of_the_typescript_catalog() {
        let catalog = include_str!("../../../packages/i18n/src/messages/en/notification.ts");
        for (key, message) in EN {
            match message {
                Message::Text(text) => {
                    assert!(catalog.contains(&format!("\"{key}\": \"{}\"", text)), "{key}");
                }
                Message::Plural { one, other } => {
                    let start = catalog.find(&format!("\"{key}\": {{")).unwrap_or_else(|| panic!("{key}"));
                    let block = &catalog[start..start + catalog[start..].find("},").unwrap()];
                    assert!(block.contains(&format!("one: \"{one}\"")), "{key}");
                    assert!(block.contains(&format!("other: \"{other}\"")), "{key}");
                }
            }
        }
    }

    #[test]
    fn the_provider_names_are_the_descriptor_table() {
        let table = include_str!("../../../packages/contracts/src/agent-providers.ts");
        for (id, name) in PROVIDER_NAMES {
            let at = table.find(&format!("    id: \"{id}\",")).unwrap_or_else(|| panic!("{id}"));
            let display = table[at..].find("displayName: ").unwrap();
            assert!(table[at + display..].starts_with(&format!("displayName: \"{name}\"")), "{id}");
        }
    }

    #[test]
    fn the_language_resolves_as_resolve_locale() {
        assert_eq!(resolve_locale("system", "en-US"), "en");
        assert_eq!(resolve_locale("system", "de-DE"), "en");
        assert_eq!(resolve_locale("fr", "en-US"), "en");
        assert_eq!(resolve_locale("en", ""), "en");
    }

    #[test]
    fn values_plurals_and_unknown_names() {
        let t = Translator::for_locale("en");
        assert_eq!(t.t("notification.channelTitle", &[("agent", "Ada".into()), ("channel", "dev".into())]), "Ada in dev");
        assert_eq!(t.t("notification.usageLimit.body", &[("count", 1.into())]), "1 agent waits. CodeBot will try again later.");
        assert_eq!(t.t("notification.usageLimit.body", &[("count", 2.into())]), "2 agents wait. CodeBot will try again later.");
        assert_eq!(t.t("notification.usageLimit.bodyResets", &[("count", 0.into()), ("reset", "3:45 PM".into())]), "0 agents wait. Resets 3:45 PM.");
        // A value that looks like a placeholder is not read again.
        assert_eq!(t.t("notification.needsApprovalFor", &[("action", "{action}".into())]), "Needs your approval: {action}");
        assert_eq!(t.t("notification.waitsForSignIn", &[]), "Waits for {provider} sign-in.");
        assert_eq!(t.t("notification.nope", &[]), "notification.nope");
    }
}
