//! `html_preview` (`#previewVisual` of `codebot-tool-router.ts`): the shell draws the page off the screen
//! ([`codebot_app_services::native_tools::PagePreview`]) and the model gets the image, the page height and the console
//! lines. Without a previewer the tool answers as the TypeScript does without `visualPreview`.
//!
//! The page is `chatVisualDocument` (`packages/contracts/src/chat-visual.ts`) with the preamble that Electron's previewer
//! gives (`chatVisualResponse(page, { appearance })`, the theme of `chatVisualAppTheme(appearance)` and the app
//! background). The theme comes from a small script, not from the URL fragment of the full chat bootstrap: the chat's
//! messages to its parent (size, links, keys) have no use in a preview.
use super::env::Res;
use super::host_env::HostEnv;
use codebot_runtime::tools::zod::S;
use codebot_runtime::tools::tool_failure;
use serde_json::{Value, json};

const HTML_LIMIT: usize = 512_000;
const MIN_WIDTH: f64 = 240.0;
const MAX_WIDTH: f64 = 1_600.0;
const DEFAULT_WIDTH: u32 = 728;
const NO_PREVIEW: &str = "This CodeBot cannot draw a page. Call html_render without a preview.";

pub const BASE_STYLE: &str = concat!(
    ":root{color-scheme:dark;--background:transparent;--foreground:CanvasText;--muted-foreground:GrayText;",
    "--border:rgba(127,127,127,.3);--card:rgba(127,127,127,.12);--radius:12px;",
    "--font-sans:system-ui,sans-serif;--font-mono:ui-monospace,monospace;scrollbar-width:none}",
    "::-webkit-scrollbar{display:none}",
    "body{margin:0;color:var(--foreground);font:14px/1.5 var(--font-sans)}",
    "img:not(a img,button img,label img){cursor:zoom-in}",
);

/// `chatVisualAppTheme(appearance)`, in its key order.
fn app_theme(appearance: &str) -> Vec<(&'static str, &'static str)> {
    let mut theme = if appearance == "light" {
        vec![
            ("--background", "#f5f5f7"),
            ("--foreground", "#141414"),
            ("--muted-foreground", "rgba(20, 20, 20, 0.64)"),
            ("--muted", "#ffffff"),
            ("--card", "#ffffff"),
            ("--card-foreground", "#141414"),
            ("--border", "rgba(20, 20, 20, 0.16)"),
            ("--accent", "#5b52df"),
            ("--destructive", "#b02a2f"),
            ("--success", "#1e6f3b"),
        ]
    } else {
        vec![
            ("--background", "#1a1a1a"),
            ("--foreground", "#ffffff"),
            ("--muted-foreground", "#979797"),
            ("--muted", "#212121"),
            ("--card", "#212121"),
            ("--card-foreground", "#ffffff"),
            ("--border", "rgba(255, 255, 255, 0.045)"),
            ("--accent", "#42a0ff"),
            ("--destructive", "#ff6069"),
            ("--success", "#31cf76"),
        ]
    };
    theme.extend([
        ("--chart-1", "#3987e5"),
        ("--chart-2", "#d95926"),
        ("--chart-3", "#199e70"),
        ("--chart-4", "#9085e9"),
        ("--chart-5", "#d6adf2"),
        ("--chart-6", "#6bc7d9"),
        ("--radius", "12px"),
        ("--font-sans", "\"Inter Variable\", -apple-system, BlinkMacSystemFont, \"Segoe UI\", sans-serif"),
        ("--font-mono", "ui-monospace, SFMono-Regular, \"SF Mono\", Menlo, Monaco, Consolas, monospace"),
    ]);
    theme
}

/// The `<head>` part of the preview page.
fn preamble(appearance: &str) -> String {
    let theme = app_theme(appearance);
    let background = theme.iter().find(|(name, _)| *name == "--background").map_or("", |(_, value)| *value);
    let variables: serde_json::Map<String, Value> = theme.iter().map(|(name, value)| ((*name).to_string(), json!(value))).collect();
    let variables = Value::Object(variables).to_string().replace("</", "<\\/");
    [
        "<meta charset=\"utf-8\">".to_string(),
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">".to_string(),
        format!("<style id=\"codebot-visual-base\">html{{background:{background}}}{BASE_STYLE}:root{{color-scheme:{appearance};}}</style>"),
        format!(
            "<script id=\"codebot-visual-bootstrap\">(()=>{{const root=document.documentElement;for(const [name,value] of Object.entries({variables}))root.style.setProperty(name,value);}})();</script>"
        ),
    ]
    .concat()
}

/// `chatVisualDocument(html, options)`: the preamble goes into the page's own `<head>` (or a new one), before any
/// script or style of the page.
pub fn chat_visual_document(html: &str, head: &str) -> String {
    let find = |pattern: &str| regex::Regex::new(pattern).expect("a document pattern").find(html);
    let opening = find(r"(?i)<(?:!--|script\b|style\b|template\b|textarea\b|title\b)").map_or(html.len(), |found| found.start());
    let standards = match find(r"(?i)<!doctype\b[^>]*>") {
        Some(doctype) if doctype.start() < opening => "",
        _ => "<!doctype html>",
    };
    for (pattern, is_head) in [(r"(?i)<head\b[^>]*>", true), (r"(?i)<html\b[^>]*>", false), (r"(?i)<!doctype\b[^>]*>", false)] {
        if let Some(found) = find(pattern).filter(|found| found.start() < opening) {
            let inserted = if is_head { head.to_string() } else { format!("<head>{head}</head>") };
            return format!("{standards}{}{inserted}{}", &html[..found.end()], &html[found.end()..]);
        }
    }
    format!("<!doctype html><html><head>{head}</head><body>{html}</body></html>")
}

/// `htmlPreviewToolSchema` (not strict): the html, the width and the appearance, or the failure for the model.
fn parse(arguments: Option<&Value>) -> Result<(String, u32, String), Value> {
    let schema = S::Obj {
        shape: vec![
            ("html", S::bounded(1, HTML_LIMIT)),
            ("width", S::Num { int: true, gt: None, gte: Some(MIN_WIDTH), max: Some(MAX_WIDTH) }.opt()),
            ("appearance", S::Enum(&["dark", "light"]).opt()),
        ],
        strict: false,
    };
    let parsed = schema
        .safe_parse(arguments)
        .map_err(|issues| tool_failure(&super::errors::profile_error_message(&super::errors::invalid(issues, true))))?;
    let html = parsed.get("html").and_then(Value::as_str).unwrap_or_default().to_string();
    let width = parsed.get("width").and_then(Value::as_f64).map_or(DEFAULT_WIDTH, |width| width as u32);
    let appearance = parsed.get("appearance").and_then(Value::as_str).unwrap_or("dark").to_string();
    Ok((html, width, appearance))
}

/// `#previewVisual(params)`.
pub async fn handle(env: &HostEnv, params: &Value) -> Res<Value> {
    let (html, width, appearance) = match parse(params.get("arguments")) {
        Ok(parsed) => parsed,
        Err(refused) => return Ok(refused),
    };
    let Some(preview) = env.host().services().shell().page_preview() else {
        return Ok(tool_failure(NO_PREVIEW));
    };
    let document = chat_visual_document(&html, &preamble(&appearance));
    Ok(match preview.capture(&document, width).await {
        Ok(image) => {
            let details = json!({ "contentHeight": image.content_height, "console": image.console });
            json!({
                "success": true,
                "contentItems": [
                    { "type": "inputText", "text": details.to_string() },
                    { "type": "inputImage", "imageUrl": image.image_url },
                ],
            })
        }
        Err(reason) => tool_failure(&reason),
    })
}

#[cfg(test)]
mod tests {
    use super::{chat_visual_document, parse};
    use serde_json::json;

    #[test]
    fn the_preamble_goes_into_the_head_of_the_page() {
        assert_eq!(chat_visual_document("<!DOCTYPE html><html><head><title>x</title></head></html>", "H"), "<!DOCTYPE html><html><head>H<title>x</title></head></html>");
        assert_eq!(chat_visual_document("<p>hi</p>", "H"), "<!doctype html><html><head>H</head><body><p>hi</p></body></html>");
        assert_eq!(chat_visual_document("<html lang=en><body>x</body></html>", "H"), "<!doctype html><html lang=en><head>H</head><body>x</body></html>");
    }

    #[test]
    fn the_width_has_bounds() {
        assert!(parse(Some(&json!({ "html": "<p>x</p>", "width": 100 }))).is_err());
        assert_eq!(parse(Some(&json!({ "html": "<p>x</p>" }))).expect("parsed").1, 728);
    }
}
