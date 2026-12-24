use std::path::Path;

use codebot_agent_host::tools::html_preview::{BASE_STYLE, chat_visual_document};

use super::preview_pages::CHAT_VISUAL_PAGE_LIMIT;

const BOOTSTRAP: &str = include_str!("chat_visual_bootstrap.js.txt");

pub fn page(bytes: &[u8], head: &str) -> Option<String> {
    if bytes.len() > CHAT_VISUAL_PAGE_LIMIT {
        return None;
    }
    let html = String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes));
    let preamble = [
        "<meta charset=\"utf-8\">",
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
        "<style id=\"codebot-visual-base\">",
        BASE_STYLE,
        "</style>",
        head,
        "<script id=\"codebot-visual-bootstrap\">",
        BOOTSTRAP,
        "</script>",
    ];
    Some(chat_visual_document(&html, &preamble.concat()))
}

pub fn page_of_file(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > CHAT_VISUAL_PAGE_LIMIT as u64 {
        return None;
    }
    page(&std::fs::read(path).ok()?, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract() -> String {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/chat-visual.ts");
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn the_script_and_the_style_are_those_of_the_contract() {
        let source = contract();
        let constant = regex::Regex::new(r#"const (CHAT_VISUAL_[A-Z_]+) = ("[^"]*"|[\d_]+);"#).unwrap();
        let (_, script) = source.split_once("const BOOTSTRAP = `").unwrap();
        let mut script = script.split_once("`;").unwrap().0.to_owned();
        for found in constant.captures_iter(&source) {
            let value = found[2].trim_matches('"').to_owned();
            let value = if found[2].starts_with('"') { value } else { value.replace('_', "") };
            script = script.replace(&format!("${{{}}}", &found[1]), &value);
        }
        assert!(!script.contains("${"), "{script}");
        assert_eq!(BOOTSTRAP, script);
        let (_, style) = source.split_once("const BASE_STYLE = [").unwrap();
        let lines = regex::Regex::new(r#"(?m)^  "(.*)",$"#).unwrap();
        let style: String = lines.captures_iter(style.split_once("].join").unwrap().0).map(|found| found[1].to_owned()).collect();
        assert_eq!(BASE_STYLE, style);
    }

    #[test]
    fn a_page_gets_the_script_before_its_own_and_a_page_over_the_limit_is_refused() {
        let page = page(b"\xef\xbb\xbf<html><head><script>own()</script></head></html>", "<base href=\"x/\">").unwrap();
        assert!(page.starts_with("<!doctype html><html><head><meta charset"), "{page}");
        let at = |text: &str| page.find(text).unwrap();
        assert!(at("<base href=\"x/\">") < at("codebot-visual-bootstrap") && at("window.codebotPage") < at("own()"));
        assert!(super::page(&vec![b'a'; CHAT_VISUAL_PAGE_LIMIT + 1], "").is_none());
    }
}
