//! The sandbox of the `run_script` browser tool (`runBrowserScript` of src/backend/browser-script.ts): the agent's
//! script runs in QuickJS (as in the TS host), not in the page. The helpers of the prelude (`click`, `evaluate`,
//! `waitFor`, ...) ask for one step at a time; the browser runs each step on the tab and answers it.
//!
//! The sandbox runs on its own thread (a QuickJS context is not `Send`), with the TS limits: 64 MiB of memory, a
//! 1 MiB stack, the script's deadline as the interrupt, at most `max_steps` steps, and a 64 KB result.
use regex::Regex;
use rquickjs::{Array, Context, Ctx, Function, Promise, Runtime, Value as JsValue};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

const MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
const STACK_LIMIT_BYTES: usize = 1024 * 1024;
const RESULT_LIMIT_CHARS: usize = 64_000;
const ERROR_LIMIT_CHARS: usize = 2_000;
const LOG_LIMIT_ENTRIES: usize = 100;
const LOG_LIMIT_CHARS: usize = 8_000;

const PRELUDE: &str = include_str!("script_prelude.js");

/// The host functions of the prelude, over plain string functions of this module (`__step` keeps its requests in the
/// sandbox; `__take` gives the next one to the loop).
const GLUE: &str = r#"
(() => {
  const queue = [];
  const define = (name, value) => Object.defineProperty(globalThis, name, { value, configurable: false, writable: false });
  define("__step", (request) => new Promise((resolve, reject) => { queue.push([String(request), resolve, reject]); }));
  define("__take", () => queue.shift());
  define("__url", (input, base, field, value) =>
    __urlJson(JSON.stringify([String(input), base === undefined ? null : String(base), field === undefined ? null : String(field), value === undefined ? null : String(value)])));
  define("__makeError", (message) => new Error(message));
  define("__errorText", (error) =>
    typeof error === "object" && error !== null && "message" in error
      ? ("name" in error ? String(error.name) : "Error") + ": " + String(error.message)
      : String(error));
})();
"#;

/// `BROWSER_VALUE_TOO_LARGE` of model-text-limit.ts.
pub const BROWSER_VALUE_TOO_LARGE: &str = "To get it, return less: select only the fields that you need, filter, or return a slice, such as JSON.stringify(value).slice(0, 12000). In run_script, work on the data in the script and return only the answer.";
pub const BROWSER_PAGE_CRASH_RELOADED: &str = "The page crashed and CodeBot loaded it again. Refs from before the crash are stale.";
pub const BROWSER_SCRIPT_USER_CONTROL_ERROR: &str = "A person took control of the tab. Wait for the release, then take a fresh snapshot.";

/// `BrowserStepOutcome`.
#[derive(Debug, Clone)]
pub enum StepOutcome {
    Ok(Option<Value>),
    Error(String),
    UserControl,
    TabClosed,
    PageCrashed,
    /// `{ dialog, note }` of `DialogTabResult`.
    Dialog { dialog: Value, note: String },
}

/// One step that the script asks for, and where its outcome goes.
pub struct StepRequest {
    pub step: Value,
    pub reply: std::sync::mpsc::Sender<StepOutcome>,
}

/// `BrowserScriptResult`.
#[derive(Debug, Clone, Default)]
pub struct ScriptResult {
    pub status: &'static str,
    pub value: Option<Value>,
    pub error: Option<String>,
    pub dialog: Option<Value>,
    pub steps: usize,
    pub log: Vec<String>,
}

pub type StepParse = Arc<dyn Fn(&Value) -> Result<Value, String> + Send + Sync>;

pub struct ScriptOptions {
    pub script: String,
    pub timeout_ms: u64,
    pub max_steps: usize,
    pub parse_step: StepParse,
    /// The address of the tab now (`location` in the script).
    pub current_url: Box<dyn Fn() -> Option<String> + Send>,
}

static PAGE_GLOBAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^ReferenceError: '?(?:document|window|navigator|localStorage|sessionStorage|fetch|page|browser|\$\$?)'? is not defined").expect("regex")
});
static SNAKE_HELPER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^ReferenceError: '?(?:wait_for|select_option|set_checked)'? is not defined").expect("regex"));
const PAGE_GLOBAL_HINT: &str = " The script runs in a sandbox, not in the page: read the page in evaluate(() => ...), and call the helpers, such as click(target), directly.";
const SNAKE_HELPER_HINT: &str = " The script helpers use camelCase: waitFor, selectOption, setChecked.";

/// `errorText(error)`: the text with its hint, at most 2 000 characters.
fn with_hint(text: String) -> String {
    let hint = if PAGE_GLOBAL.is_match(&text) {
        PAGE_GLOBAL_HINT
    } else if SNAKE_HELPER.is_match(&text) {
        SNAKE_HELPER_HINT
    } else {
        ""
    };
    format!("{text}{hint}").chars().take(ERROR_LIMIT_CHARS).collect()
}

fn error_text<'js>(ctx: &Ctx<'js>, error: JsValue<'js>) -> String {
    let text = ctx
        .globals()
        .get::<_, Function>("__errorText")
        .and_then(|describe| describe.call::<_, String>((error,)))
        .unwrap_or_else(|_| "Error: The script failed.".to_string());
    with_hint(text)
}

/// `scriptUrl(input, base, field, value)`: the parts of the address as JSON, or none for an address that does not parse.
fn script_url(arguments: &str) -> Option<String> {
    let [input, base, field, value]: [Option<String>; 4] = serde_json::from_str(arguments).ok()?;
    let input = input.unwrap_or_default();
    let mut url = match base {
        Some(base) => url::Url::parse(&base).ok()?.join(&input).ok()?,
        None => url::Url::parse(&input).ok()?,
    };
    if let (Some(field), Some(value)) = (field.as_deref(), value.as_deref()) {
        let value = value.to_string();
        let changed = match field {
            "href" => url::Url::parse(&value).map(|next| url = next).map_err(|_| ()),
            "protocol" => url.set_scheme(value.trim_end_matches(':')),
            "username" => url.set_username(&value),
            "password" => url.set_password(Some(&value)),
            "host" => url.set_host(Some(&value)).map_err(|_| ()),
            "hostname" => url.set_host(Some(&value)).map_err(|_| ()),
            "port" => url.set_port(if value.is_empty() { None } else { value.parse().ok() }),
            "pathname" => {
                url.set_path(&value);
                Ok(())
            }
            "search" => {
                url.set_query(Some(value.trim_start_matches('?')).filter(|query| !query.is_empty()));
                Ok(())
            }
            "hash" => {
                url.set_fragment(Some(value.trim_start_matches('#')).filter(|hash| !hash.is_empty()));
                Ok(())
            }
            _ => Ok(()),
        };
        // A setter that does not apply keeps the address, as in the URL standard.
        let _ = changed;
    }
    let part = |text: Option<&str>, prefix: &str| text.filter(|t| !t.is_empty()).map(|t| format!("{prefix}{t}")).unwrap_or_default();
    let hostname = url.host_str().unwrap_or_default().to_string();
    let port = url.port().map(|port| port.to_string()).unwrap_or_default();
    let host = if port.is_empty() { hostname.clone() } else { format!("{hostname}:{port}") };
    let origin = url.origin().ascii_serialization();
    Some(
        serde_json::json!({
            "href": url.as_str(),
            "origin": origin,
            "protocol": format!("{}:", url.scheme()),
            "username": url.username(),
            "password": url.password().unwrap_or_default(),
            "host": host,
            "hostname": hostname,
            "port": port,
            "pathname": url.path(),
            "search": part(url.query(), "?"),
            "hash": part(url.fragment(), "#"),
        })
        .to_string(),
    )
}

/// Runs the script until it ends (blocking: call it on its own thread). Each step goes to `steps`; the thread waits
/// for its outcome until the deadline.
pub fn run_script_blocking(options: ScriptOptions, steps: tokio::sync::mpsc::UnboundedSender<StepRequest>) -> ScriptResult {
    let deadline = Instant::now() + Duration::from_millis(options.timeout_ms);
    let log = Rc::new(RefCell::new((Vec::<String>::new(), 0usize)));
    let finish = |status: &'static str, error: Option<String>, steps_done: usize, log: &Rc<RefCell<(Vec<String>, usize)>>| ScriptResult {
        status,
        error,
        steps: steps_done,
        log: log.borrow().0.clone(),
        ..ScriptResult::default()
    };
    let (runtime, context) = match Runtime::new().and_then(|runtime| Context::full(&runtime).map(|context| (runtime, context))) {
        Ok(pair) => pair,
        Err(error) => return finish("failed", Some(format!("Error: The script sandbox did not start: {error}")), 0, &log),
    };
    runtime.set_memory_limit(MEMORY_LIMIT_BYTES);
    runtime.set_max_stack_size(STACK_LIMIT_BYTES);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let ScriptOptions { script, max_steps, parse_step, current_url, .. } = options;
    context.with(|ctx| {
        let timed_out = |steps_done: usize| finish("timeout", Some("The script ran past its timeout.".to_string()), steps_done, &log);
        let globals = ctx.globals();
        let log_sink = log.clone();
        let installed = (|| -> rquickjs::Result<()> {
            globals.set(
                "__log",
                Function::new(ctx.clone(), move |line: String| {
                    let mut sink = log_sink.borrow_mut();
                    if sink.0.len() >= LOG_LIMIT_ENTRIES || sink.1 >= LOG_LIMIT_CHARS {
                        return;
                    }
                    let kept: String = line.chars().take(LOG_LIMIT_CHARS - sink.1).collect();
                    sink.1 += kept.chars().count();
                    sink.0.push(kept);
                })?,
            )?;
            globals.set("__urlJson", Function::new(ctx.clone(), |arguments: String| script_url(&arguments))?)?;
            globals.set("__location", Function::new(ctx.clone(), move || current_url())?)?;
            ctx.eval::<(), _>(GLUE)?;
            Ok(())
        })();
        if installed.is_err() {
            let error = ctx.catch();
            return finish("failed", Some(error_text(&ctx, error)), 0, &log);
        }
        if ctx.eval::<(), _>(PRELUDE).is_err() {
            let error = ctx.catch();
            return finish("failed", Some(error_text(&ctx, error)), 0, &log);
        }
        let promise: Promise = match ctx.eval(format!("(async () => {{\n{script}\n}})()")) {
            Ok(promise) => promise,
            Err(_) => {
                let error = ctx.catch();
                return finish("failed", Some(error_text(&ctx, error)), 0, &log);
            }
        };
        let take: Function = match globals.get("__take") {
            Ok(take) => take,
            Err(_) => return finish("failed", Some("Error: The script sandbox has no step queue.".to_string()), 0, &log),
        };
        let make_error: Option<Function> = globals.get("__makeError").ok();
        let mut timers: Vec<(Instant, Function)> = Vec::new();
        let mut steps_done = 0usize;
        loop {
            let now = Instant::now();
            let (due, later): (Vec<_>, Vec<_>) = timers.drain(..).partition(|(at, _)| *at <= now);
            timers = later;
            for (_, resolve) in due {
                let _ = resolve.call::<_, ()>(());
            }
            match promise.finish::<JsValue>() {
                Ok(value) => {
                    let text = match ctx.json_stringify(value) {
                        Ok(text) => text.and_then(|text| text.to_string().ok()),
                        Err(_) => {
                            let error = ctx.catch();
                            return finish("failed", Some(error_text(&ctx, error)), steps_done, &log);
                        }
                    };
                    let Some(text) = text else { return finish("completed", None, steps_done, &log) };
                    if text.chars().count() > RESULT_LIMIT_CHARS {
                        let error = format!("The script result is larger than 64 KB. {BROWSER_VALUE_TOO_LARGE}");
                        return finish("failed", Some(error), steps_done, &log);
                    }
                    let mut result = finish("completed", None, steps_done, &log);
                    result.value = serde_json::from_str(&text).ok();
                    return result;
                }
                Err(rquickjs::Error::WouldBlock) => {}
                Err(_) => {
                    if Instant::now() >= deadline {
                        return timed_out(steps_done);
                    }
                    let error = ctx.catch();
                    return finish("failed", Some(error_text(&ctx, error)), steps_done, &log);
                }
            }
            let next: Option<Array> = take.call::<_, JsValue>(()).ok().and_then(|value| value.into_array());
            let Some(next) = next else {
                if let Some(first) = timers.iter().map(|(at, _)| *at).min() {
                    if first >= deadline {
                        return timed_out(steps_done);
                    }
                    std::thread::sleep(first.saturating_duration_since(Instant::now()));
                    continue;
                }
                let error = "The script waits for a promise that no helper settles. Await only the browser helpers.";
                return finish("failed", Some(error.to_string()), steps_done, &log);
            };
            let request: String = next.get(0).unwrap_or_default();
            let (Ok(resolve), Ok(reject)) = (next.get::<Function>(1), next.get::<Function>(2)) else {
                return finish("failed", Some("Error: The script step queue is broken.".to_string()), steps_done, &log);
            };
            let reject_with = |message: String| {
                if let Some(make_error) = &make_error
                    && let Ok(error) = make_error.call::<_, JsValue>((message,))
                {
                    let _ = reject.call::<_, ()>((error,));
                }
            };
            if steps_done >= max_steps {
                let error = format!("The script asked for more than {max_steps} steps.");
                return finish("step_limit", Some(error), steps_done, &log);
            }
            steps_done += 1;
            let parsed = serde_json::from_str::<Value>(&request).map_err(|error| error.to_string()).and_then(|value| parse_step(&value));
            let step = match parsed {
                Ok(step) => step,
                Err(message) => {
                    reject_with(with_hint(format!("Error: {message}")));
                    continue;
                }
            };
            if step["action"] == "sleep" {
                let ms = step["ms"].as_u64().unwrap_or(0);
                timers.push((Instant::now() + Duration::from_millis(ms), resolve));
                continue;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return timed_out(steps_done);
            }
            let (reply, outcome) = std::sync::mpsc::channel();
            if steps.send(StepRequest { step, reply }).is_err() {
                return finish("failed", Some("Error: The browser stopped.".to_string()), steps_done, &log);
            }
            let Ok(outcome) = outcome.recv_timeout(remaining) else { return timed_out(steps_done) };
            match outcome {
                StepOutcome::Ok(value) => {
                    let answered = match value {
                        None => resolve.call::<_, ()>(()),
                        Some(value) => resolve.call::<_, ()>((value.to_string(),)),
                    };
                    if answered.is_err() {
                        let _ = ctx.catch();
                    }
                }
                StepOutcome::Error(message) => reject_with(message),
                StepOutcome::UserControl => {
                    return finish("user_control", Some(BROWSER_SCRIPT_USER_CONTROL_ERROR.to_string()), steps_done, &log);
                }
                StepOutcome::TabClosed => return finish("tab_closed", Some("A step closed the tab.".to_string()), steps_done, &log),
                StepOutcome::PageCrashed => {
                    return finish("page_crashed", Some(BROWSER_PAGE_CRASH_RELOADED.to_string()), steps_done, &log);
                }
                StepOutcome::Dialog { dialog, note } => {
                    let mut result = finish("dialog", Some(format!("A step opened a page dialog. {note}")), steps_done, &log);
                    result.dialog = Some(dialog);
                    return result;
                }
            }
        }
    })
}

