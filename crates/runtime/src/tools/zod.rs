//! A small validator that gives the same issues (paths, English messages and JSON detail) as the zod 4 schemas of the
//! tool definitions. It is not a general zod port: it covers the building blocks that the ported tools use (strings with
//! trim, min, max and a pattern; numbers with int, positive and max; booleans; null; optional; nullable; arrays; enums;
//! unions of primitives; strict objects). The tests compare it with recorded zod output (`tests/tools_*.rs`).
//!
//! Values come from JSON, so JavaScript's `undefined` is a missing key (`None`) and `NaN` never occurs.

use serde_json::{Map, Number, Value, json};

#[derive(Debug, Clone, PartialEq)]
pub enum Seg {
    Key(String),
    Idx(usize),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub path: Vec<Seg>,
    pub code: Code,
    pub message: String,
    /// For `too_big` on a string: `(maximum, length of the input)`. `profileToolErrorMessage` words that one apart.
    pub string_too_big: Option<(usize, usize)>,
    /// The members of zod's issue object that come before `path` (`code` included), in zod's order.
    pub fields: Vec<(&'static str, Value)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Code {
    InvalidType,
    TooSmall,
    TooBig,
    InvalidValue,
    InvalidFormat,
    InvalidUnion,
    UnrecognizedKeys,
}

impl Code {
    fn name(self) -> &'static str {
        match self {
            Code::InvalidType => "invalid_type",
            Code::TooSmall => "too_small",
            Code::TooBig => "too_big",
            Code::InvalidValue => "invalid_value",
            Code::InvalidFormat => "invalid_format",
            Code::InvalidUnion => "invalid_union",
            Code::UnrecognizedKeys => "unrecognized_keys",
        }
    }
}

impl Issue {
    /// `unsupportedFields(issue)`: the keys of an `unrecognized_keys` issue, and the object that does not take them.
    pub fn unsupported_fields(&self) -> String {
        let keys = self.fields.iter().find(|(name, _)| *name == "keys").and_then(|(_, keys)| keys.as_array());
        let keys: Vec<String> = keys.into_iter().flatten().filter_map(Value::as_str).map(|key| format!("\"{key}\"")).collect();
        let (word, them) = if keys.len() == 1 { ("key", "it") } else { ("keys", "them") };
        let place = if self.path.is_empty() { String::new() } else { format!(" in {}", self.path_text()) };
        format!("Unrecognized {word}{place}: {}. Remove {them}.", keys.join(", "))
    }

    /// The issue as zod's `JSON.stringify` shows it.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        // `input` (an issue of a parse with `{ reportInput: true }`) comes after `message`, as zod puts it.
        for (key, value) in self.fields.iter().filter(|(key, _)| *key != "input") {
            map.insert((*key).to_string(), value.clone());
        }
        let path: Vec<Value> = self
            .path
            .iter()
            .map(|s| match s {
                Seg::Key(k) => Value::String(k.clone()),
                Seg::Idx(i) => Value::from(*i as u64),
            })
            .collect();
        map.insert("path".into(), Value::Array(path));
        map.insert("message".into(), Value::String(self.message.clone()));
        if let Some((_, input)) = self.fields.iter().find(|(key, _)| *key == "input") {
            map.insert("input".into(), input.clone());
        }
        Value::Object(map)
    }

    /// `path.join(".")`, empty for the root.
    pub fn path_text(&self) -> String {
        let parts: Vec<String> = self
            .path
            .iter()
            .map(|s| match s {
                Seg::Key(k) => k.clone(),
                Seg::Idx(i) => i.to_string(),
            })
            .collect();
        parts.join(".")
    }
}

/// `error.message` of a `ZodError`: the pretty JSON (2 spaces) of its issues.
pub fn error_message(issues: &[Issue]) -> String {
    let list = Value::Array(issues.iter().map(Issue::to_json).collect());
    serde_json::to_string_pretty(&list).unwrap_or_default()
}

/// `z.prettifyError`: the issues sorted by path length (a stable sort), one block per issue: `✖ message` and,
/// for a path, `  → at a.b[0]`.
pub fn prettify(issues: &[Issue]) -> String {
    let mut sorted: Vec<&Issue> = issues.iter().collect();
    sorted.sort_by_key(|issue| issue.path.len());
    let mut lines: Vec<String> = Vec::new();
    for issue in sorted {
        lines.push(format!("✖ {}", issue.message));
        if !issue.path.is_empty() {
            lines.push(format!("  → at {}", dot_path(&issue.path)));
        }
    }
    lines.join("\n")
}

/// zod's `toDotPath`: an index is `[0]`; a key with a character outside `[A-Za-z0-9_$]` is `["key"]`; any other key is
/// joined with a dot.
fn dot_path(path: &[Seg]) -> String {
    let mut out = String::new();
    for seg in path {
        match seg {
            Seg::Idx(n) => out.push_str(&format!("[{n}]")),
            Seg::Key(k)
                if k.chars()
                    .any(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '$')) =>
            {
                out.push_str(&format!(
                    "[{}]",
                    serde_json::to_string(k).unwrap_or_default()
                ));
            }
            Seg::Key(k) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(k);
            }
        }
    }
    out
}

/// `received` in "Invalid input: expected X, received Y".
fn received(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// A string pattern: the test and the source text zod prints (`/.../u`).
#[derive(Clone, Copy)]
pub struct Pattern {
    pub matches: fn(&str) -> bool,
    pub source: &'static str,
}

impl std::fmt::Debug for Pattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pattern({})", self.source)
    }
}

#[derive(Debug, Clone)]
pub enum S {
    Str {
        trim: bool,
        min: Option<usize>,
        max: Option<usize>,
        pattern: Option<Pattern>,
    },
    /// `z.number()` with `.int()` and the checks `.positive()` (`gt`), `.min()` (`gte`) and `.max()`.
    Num {
        int: bool,
        gt: Option<f64>,
        gte: Option<f64>,
        max: Option<f64>,
    },
    Bool,
    Null,
    Opt(Box<S>),
    Nullable(Box<S>),
    Arr {
        item: Box<S>,
        min: Option<usize>,
        max: Option<usize>,
    },
    Enum(&'static [&'static str]),
    Union(Vec<S>),
    Obj {
        shape: Vec<(&'static str, S)>,
        strict: bool,
    },
    /// Any JSON value (`z.unknown()`).
    Any,
}

pub const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn push(
    issues: &mut Vec<Issue>,
    path: &[Seg],
    code: Code,
    message: String,
    fields: Vec<(&'static str, Value)>,
) {
    // zod writes `expected` and `origin` before `code`, the other members after it (unless the caller gave `code`)
    let all = if fields.iter().any(|(k, _)| *k == "code") {
        fields
    } else {
        let (before, after): (Vec<_>, Vec<_>) = fields
            .into_iter()
            .partition(|(k, _)| matches!(*k, "expected" | "origin"));
        let mut all = before;
        all.push(("code", json!(code.name())));
        all.extend(after);
        all
    };
    issues.push(Issue {
        path: path.to_vec(),
        code,
        message,
        string_too_big: None,
        fields: all,
    });
}

fn js_integer(n: &Number) -> Option<f64> {
    let x = n.as_f64()?;
    (x.is_finite() && x.fract() == 0.0).then_some(x)
}

impl S {
    pub fn string() -> S {
        S::Str {
            trim: false,
            min: None,
            max: None,
            pattern: None,
        }
    }
    /// `z.string().min(min).max(max)`.
    pub fn bounded(min: usize, max: usize) -> S {
        S::Str {
            trim: false,
            min: Some(min),
            max: Some(max),
            pattern: None,
        }
    }
    /// `z.string().trim().min(min).max(max)`.
    pub fn trimmed(min: usize, max: usize) -> S {
        S::Str {
            trim: true,
            min: Some(min),
            max: Some(max),
            pattern: None,
        }
    }
    pub fn int() -> S {
        S::Num {
            int: true,
            gt: None,
            gte: None,
            max: None,
        }
    }
    /// `z.string().regex(pattern)`.
    pub fn pattern(pattern: Pattern) -> S {
        S::Str {
            trim: false,
            min: None,
            max: None,
            pattern: Some(pattern),
        }
    }
    /// `z.number().int().positive().max(Number.MAX_SAFE_INTEGER)`.
    pub fn revision() -> S {
        S::Num {
            int: true,
            gt: Some(0.0),
            gte: None,
            max: Some(MAX_SAFE_INTEGER),
        }
    }
    pub fn opt(self) -> S {
        S::Opt(Box::new(self))
    }
    pub fn nullable(self) -> S {
        S::Nullable(Box::new(self))
    }
    pub fn array(item: S) -> S {
        S::Arr {
            item: Box::new(item),
            min: None,
            max: None,
        }
    }
    pub fn strict(shape: Vec<(&'static str, S)>) -> S {
        S::Obj {
            shape,
            strict: true,
        }
    }

    /// Parse `value` (`None` is a missing value). The outer `None` means there are issues (they are in `issues`); the
    /// inner `None` is a missing optional value. Strings come back trimmed where the schema trims.
    pub fn parse(
        &self,
        value: Option<&Value>,
        path: &mut Vec<Seg>,
        issues: &mut Vec<Issue>,
    ) -> Option<Option<Value>> {
        let invalid_type = |issues: &mut Vec<Issue>,
                            path: &[Seg],
                            expected: &'static str,
                            value: Option<&Value>| {
            push(
                issues,
                path,
                Code::InvalidType,
                format!(
                    "Invalid input: expected {expected}, received {}",
                    received(value)
                ),
                vec![("expected", json!(expected))],
            );
        };
        match self {
            S::Any => Some(value.cloned()),
            S::Opt(inner) => match value {
                None => Some(None),
                Some(_) => inner.parse(value, path, issues),
            },
            S::Nullable(inner) => match value {
                Some(Value::Null) => Some(Some(Value::Null)),
                _ => inner.parse(value, path, issues),
            },
            S::Bool => match value {
                Some(Value::Bool(b)) => Some(Some(Value::Bool(*b))),
                _ => {
                    invalid_type(issues, path, "boolean", value);
                    None
                }
            },
            S::Null => match value {
                Some(Value::Null) => Some(Some(Value::Null)),
                _ => {
                    invalid_type(issues, path, "null", value);
                    None
                }
            },
            S::Str {
                trim,
                min,
                max,
                pattern,
            } => {
                let Some(Value::String(text)) = value else {
                    invalid_type(issues, path, "string", value);
                    // zod 4 runs the length checks on every value that has a length, so an array is measured too.
                    if let Some(Value::Array(items)) = value {
                        if let Some(min) = min
                            && items.len() < *min
                        {
                            push(
                                issues,
                                path,
                                Code::TooSmall,
                                format!("Too small: expected array to have >={min} items"),
                                vec![
                                    ("origin", json!("array")),
                                    ("minimum", json!(min)),
                                    ("inclusive", json!(true)),
                                ],
                            );
                        }
                        if let Some(max) = max
                            && items.len() > *max
                        {
                            push(
                                issues,
                                path,
                                Code::TooBig,
                                format!("Too big: expected array to have <={max} items"),
                                vec![
                                    ("origin", json!("array")),
                                    ("maximum", json!(max)),
                                    ("inclusive", json!(true)),
                                ],
                            );
                        }
                    }
                    return None;
                };
                let text = if *trim {
                    crate::js_text::js_trim(text)
                } else {
                    text.as_str()
                };
                // zod 4 counts Unicode code points; the message of `profileToolErrorMessage` quotes the UTF-16 `input.length`.
                let utf16 = crate::js_text::utf16_len(text);
                let length = text.chars().count();
                let before = issues.len();
                if let Some(min) = min
                    && length < *min
                {
                    push(
                        issues,
                        path,
                        Code::TooSmall,
                        format!("Too small: expected string to have >={min} characters"),
                        vec![
                            ("origin", json!("string")),
                            ("minimum", json!(min)),
                            ("inclusive", json!(true)),
                        ],
                    );
                }
                if let Some(max) = max
                    && length > *max
                {
                    push(
                        issues,
                        path,
                        Code::TooBig,
                        format!("Too big: expected string to have <={max} characters"),
                        vec![
                            ("origin", json!("string")),
                            ("maximum", json!(max)),
                            ("inclusive", json!(true)),
                        ],
                    );
                    if let Some(last) = issues.last_mut() {
                        last.string_too_big = Some((*max, utf16));
                    }
                }
                if let Some(pattern) = pattern
                    && !(pattern.matches)(text)
                {
                    push(
                        issues,
                        path,
                        Code::InvalidFormat,
                        format!("Invalid string: must match pattern {}", pattern.source),
                        vec![
                            ("origin", json!("string")),
                            ("format", json!("regex")),
                            ("pattern", json!(pattern.source)),
                        ],
                    );
                }
                (issues.len() == before).then(|| Some(Value::String(text.to_string())))
            }
            S::Num { int, gt, gte, max } => {
                let Some(Value::Number(n)) = value else {
                    invalid_type(issues, path, "number", value);
                    return None;
                };
                let x = n.as_f64()?;
                let before = issues.len();
                if *int {
                    if js_integer(n).is_none() {
                        push(
                            issues,
                            path,
                            Code::InvalidType,
                            "Invalid input: expected int, received number".into(),
                            vec![
                                ("expected", json!("int")),
                                ("format", json!("safeint")),
                                ("code", json!("invalid_type")),
                            ],
                        );
                        return None;
                    }
                    let note = "Integers must be within the safe integer range.";
                    if x > MAX_SAFE_INTEGER {
                        issues.push(Issue {
                            path: path.clone(),
                            code: Code::TooBig,
                            message: format!(
                                "Too big: expected int to be <={}",
                                MAX_SAFE_INTEGER as i64
                            ),
                            string_too_big: None,
                            fields: vec![
                                ("code", json!("too_big")),
                                ("maximum", json!(MAX_SAFE_INTEGER as i64)),
                                ("note", json!(note)),
                                ("origin", json!("int")),
                                ("inclusive", json!(true)),
                            ],
                        });
                    } else if x < -MAX_SAFE_INTEGER {
                        issues.push(Issue {
                            path: path.clone(),
                            code: Code::TooSmall,
                            message: format!(
                                "Too small: expected int to be >={}",
                                -(MAX_SAFE_INTEGER as i64)
                            ),
                            string_too_big: None,
                            fields: vec![
                                ("code", json!("too_small")),
                                ("minimum", json!(-(MAX_SAFE_INTEGER as i64))),
                                ("note", json!(note)),
                                ("origin", json!("int")),
                                ("inclusive", json!(true)),
                            ],
                        });
                    }
                }
                if let Some(g) = gt
                    && x <= *g
                {
                    push(
                        issues,
                        path,
                        Code::TooSmall,
                        format!("Too small: expected number to be >{}", js_number(*g)),
                        vec![
                            ("origin", json!("number")),
                            ("minimum", number(*g)),
                            ("inclusive", json!(false)),
                        ],
                    );
                }
                if let Some(g) = gte
                    && x < *g
                {
                    push(
                        issues,
                        path,
                        Code::TooSmall,
                        format!("Too small: expected number to be >={}", js_number(*g)),
                        vec![
                            ("origin", json!("number")),
                            ("minimum", number(*g)),
                            ("inclusive", json!(true)),
                        ],
                    );
                }
                if let Some(m) = max
                    && x > *m
                {
                    push(
                        issues,
                        path,
                        Code::TooBig,
                        format!("Too big: expected number to be <={}", js_number(*m)),
                        vec![
                            ("origin", json!("number")),
                            ("maximum", number(*m)),
                            ("inclusive", json!(true)),
                        ],
                    );
                }
                (issues.len() == before).then(|| Some(Value::Number(n.clone())))
            }
            S::Enum(options) => match value {
                Some(Value::String(s)) if options.contains(&s.as_str()) => {
                    Some(Some(Value::String(s.clone())))
                }
                _ => {
                    let list: Vec<String> = options.iter().map(|o| format!("\"{o}\"")).collect();
                    push(
                        issues,
                        path,
                        Code::InvalidValue,
                        format!("Invalid option: expected one of {}", list.join("|")),
                        vec![("values", json!(options))],
                    );
                    None
                }
            },
            S::Union(options) => {
                let mut errors: Vec<Value> = Vec::new();
                for option in options {
                    let mut scratch = Vec::new();
                    if let Some(parsed) = option.parse(value, &mut Vec::new(), &mut scratch) {
                        return Some(parsed);
                    }
                    errors.push(Value::Array(scratch.iter().map(Issue::to_json).collect()));
                }
                push(
                    issues,
                    path,
                    Code::InvalidUnion,
                    "Invalid input".into(),
                    vec![("errors", Value::Array(errors))],
                );
                None
            }
            S::Arr { item, min, max } => {
                let Some(Value::Array(items)) = value else {
                    invalid_type(issues, path, "array", value);
                    return None;
                };
                let before = issues.len();
                if let Some(min) = min
                    && items.len() < *min
                {
                    push(
                        issues,
                        path,
                        Code::TooSmall,
                        format!("Too small: expected array to have >={min} items"),
                        vec![
                            ("origin", json!("array")),
                            ("minimum", json!(min)),
                            ("inclusive", json!(true)),
                        ],
                    );
                }
                if let Some(max) = max
                    && items.len() > *max
                {
                    push(
                        issues,
                        path,
                        Code::TooBig,
                        format!("Too big: expected array to have <={max} items"),
                        vec![
                            ("origin", json!("array")),
                            ("maximum", json!(max)),
                            ("inclusive", json!(true)),
                        ],
                    );
                }
                let mut out = Vec::new();
                for (index, entry) in items.iter().enumerate() {
                    path.push(Seg::Idx(index));
                    let parsed = item.parse(Some(entry), path, issues);
                    path.pop();
                    if let Some(Some(v)) = parsed {
                        out.push(v);
                    }
                }
                (issues.len() == before).then(|| Some(Value::Array(out)))
            }
            S::Obj { shape, strict } => {
                let Some(Value::Object(map)) = value else {
                    invalid_type(issues, path, "object", value);
                    return None;
                };
                let before = issues.len();
                let mut out = Map::new();
                for (key, schema) in shape {
                    path.push(Seg::Key((*key).to_string()));
                    let parsed = schema.parse(map.get(*key), path, issues);
                    path.pop();
                    if let Some(Some(v)) = parsed {
                        out.insert((*key).to_string(), v);
                    }
                }
                if *strict {
                    let unknown: Vec<&String> = map
                        .keys()
                        .filter(|k| !shape.iter().any(|(name, _)| name == k))
                        .collect();
                    if !unknown.is_empty() {
                        let list: Vec<String> =
                            unknown.iter().map(|k| format!("\"{k}\"")).collect();
                        let message = if list.len() == 1 {
                            format!("Unrecognized key: {}", list[0])
                        } else {
                            format!("Unrecognized keys: {}", list.join(", "))
                        };
                        push(
                            issues,
                            path,
                            Code::UnrecognizedKeys,
                            message,
                            vec![("keys", json!(unknown))],
                        );
                    }
                }
                (issues.len() == before).then(|| Some(Value::Object(out)))
            }
        }
    }

    /// `schema.safeParse(value)`: the parsed value, or the issues.
    pub fn safe_parse(&self, value: Option<&Value>) -> Result<Value, Vec<Issue>> {
        let mut issues = Vec::new();
        match self.parse(value, &mut Vec::new(), &mut issues) {
            Some(parsed) if issues.is_empty() => Ok(parsed.unwrap_or(Value::Null)),
            _ => Err(issues),
        }
    }
}

fn number(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() <= MAX_SAFE_INTEGER {
        json!(x as i64)
    } else {
        json!(x)
    }
}

/// How JavaScript writes a number in a message.
fn js_number(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e21 {
        format!("{}", x as i64)
    } else {
        format!("{x}")
    }
}

/// `profileToolErrorMessage(error)` for a `ZodError`: the issues in plain words, then the retry line.
pub fn profile_tool_error_message(issues: &[Issue]) -> String {
    let details: Vec<String> = issues
        .iter()
        .map(|issue| {
            if issue.code == Code::UnrecognizedKeys {
                return issue.unsupported_fields();
            }
            let field = match issue.path_text() {
                p if p.is_empty() => "arguments".to_string(),
                p => p,
            };
            // `profileToolErrorMessage` has a wording for a `too_big` string issue that carries `input`, but zod does not
            // put `input` into its issues here (the recording shows the plain message), so that wording never applies.
            format!("{field}: {}", issue.message)
        })
        .collect();
    format!("{} Correct the arguments and retry.", details.join(" "))
}
