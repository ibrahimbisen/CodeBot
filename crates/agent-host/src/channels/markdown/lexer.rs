//! The `marked` 18.1.1 lexer (`Lexer` and `Tokenizer`), GFM with `breaks`, as `markdownPreviewText` runs it.
use super::ext;
use super::re::Re;
use super::rules::RULES;
use codebot_runtime::js_text::{js_trim, js_trim_end, utf16_len};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

/// A token array that several tokens may share (the `inlineQueue` fills the array a block token already holds).
pub type Shared = Rc<RefCell<Vec<Token>>>;

fn shared(tokens: Vec<Token>) -> Shared {
    Rc::new(RefCell::new(tokens))
}

/// A `marked` token: the fields that `markdownPreviewText` reads, and those that the lexer reads back.
#[derive(Clone, Default)]
pub struct Token {
    pub kind: &'static str,
    pub raw: String,
    pub text: Option<String>,
    pub tokens: Option<Shared>,
    pub items: Vec<Token>,
    pub header: Vec<Shared>,
    pub rows: Vec<Vec<Shared>>,
    pub loose: bool,
    pub task: bool,
    pub tag: String,
}

impl Token {
    fn new(kind: &'static str, raw: impl Into<String>) -> Self {
        Self { kind, raw: raw.into(), ..Self::default() }
    }
    fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }
    pub fn children(&self) -> Vec<Token> {
        self.tokens.as_ref().map(|tokens| tokens.borrow().clone()).unwrap_or_default()
    }
}

// ---------- the rules ----------

fn table() -> &'static HashMap<&'static str, Re> {
    static TABLE: OnceLock<HashMap<&'static str, Re>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let tags = ["script", "pre", "style", "textarea"];
        RULES
            .iter()
            .map(|(name, source, flags)| {
                let mut source = source.to_string();
                if *name == "block.html" {
                    // The case-insensitive back reference `<\/\1>` is written out for the four tags.
                    let group = r"<(script|pre|style|textarea)[\s>][\s\S]*?(?:<\/\1>[^\n]*\n*|$)";
                    let unrolled = tags
                        .iter()
                        .map(|tag| format!(r"<{tag}[\s>][\s\S]*?(?:<\/{tag}>[^\n]*\n*|$)"))
                        .collect::<Vec<_>>()
                        .join("|");
                    source = source.replace(group, &format!("(?:{unrolled})"));
                }
                (*name, Re::new(&source, flags))
            })
            .collect()
    })
}

fn rx(name: &str) -> &'static Re {
    table().get(name).unwrap_or_else(|| panic!("missing marked rule {name}"))
}

/// `rules.other.listItemRegex(bull)`.
fn list_item_regex(bull: &str) -> Rc<Re> {
    thread_local! {
        static CACHE: RefCell<HashMap<String, Rc<Re>>> = RefCell::new(HashMap::new());
    }
    CACHE.with(|cache| {
        Rc::clone(cache.borrow_mut().entry(bull.to_string()).or_insert_with(|| {
            let (_, source, flags) = RULES.iter().find(|rule| rule.0 == "other.listItemRegex").expect("listItemRegex rule");
            Rc::new(Re::new(&source.replace("BULL", bull), flags))
        }))
    })
}

/// `cachedIndentRegex(name)(indent)`: `Math.max(0, Math.min(3, indent - 1))`.
fn indent_rule(name: &str, indent: usize) -> &'static Re {
    let index = indent.saturating_sub(1).min(3);
    rx(&format!("other.{name}.{index}"))
}

// ---------- string helpers (the JS helpers of marked) ----------

/// `e.substring(n)`: a count past the end gives "" (a block token can be longer than its source).
fn skip(e: &str, n: usize) -> &str {
    e.get(n..).unwrap_or("")
}

/// `&s[..n]` with `n` moved down to a char boundary (and clamped to the length): never panics.
fn head(s: &str, n: usize) -> &str {
    let mut n = n.min(s.len());
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// `&s[n..]` with `n` moved up to a char boundary (and clamped to the length): never panics.
fn tail(s: &str, n: usize) -> &str {
    let mut n = n.min(s.len());
    while !s.is_char_boundary(n) {
        n += 1;
    }
    &s[n..]
}

/// `s.slice(n)` for `n` UTF-16 units.
fn slice_units(s: &str, n: usize) -> &str {
    let mut units = 0;
    for (at, c) in s.char_indices() {
        if units >= n {
            return &s[at..];
        }
        units += c.len_utf16();
    }
    ""
}

/// `A(a, e)`: `a` without trailing `e`.
fn rtrim_char(a: &str, e: char) -> &str {
    a.trim_end_matches(e)
}

/// `ae(a)`: drops trailing blank lines when there are more than one.
fn trim_blank_lines(a: &str) -> String {
    let lines: Vec<&str> = a.split('\n').collect();
    let mut last = lines.len() as isize - 1;
    while last >= 0 && rx("other.blankLine").is_match(lines[last as usize]) {
        last -= 1;
    }
    if lines.len() as isize - last <= 2 { a.to_string() } else { lines[..(last + 1) as usize].join("\n") }
}

/// `v(a)`: the key of a link label.
fn label_key(a: &str) -> String {
    js_trim(a).to_lowercase().to_uppercase().to_lowercase()
}

/// `le(a, [open, close])`: the index of the unmatched close, `-2` for unmatched opens, else `-1`.
fn bracket_index(a: &str, open: char, close: char) -> isize {
    if !a.contains(open) && !a.contains(close) {
        return -1;
    }
    let mut depth = 0isize;
    let mut chars = a.char_indices();
    while let Some((at, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth < 0 {
                return at as isize;
            }
        }
    }
    if depth > 0 { -2 } else { -1 }
}

/// `X(a, e)`: tabs to spaces from column `e`.
fn expand_tabs(a: &str, start: usize) -> String {
    let mut column = start;
    let mut out = String::new();
    for c in a.chars() {
        if c == '\t' {
            let width = 4 - column % 4;
            out.push_str(&" ".repeat(width));
            column += width;
        } else {
            out.push(c);
            column += 1;
        }
    }
    out
}

/// `oe(a, e)`: the cells of a table row.
fn split_cells(a: &str, count: usize) -> Vec<String> {
    let bytes = a.as_bytes();
    let spaced = rx("other.findPipe").replace_all(a, |caps| {
        let mut escaped = false;
        let mut at = caps.start();
        while at > 0 && bytes[at - 1] == b'\\' {
            escaped = !escaped;
            at -= 1;
        }
        if escaped { "|".to_string() } else { " |".to_string() }
    });
    let mut cells: Vec<String> = spaced.split(" |").map(str::to_string).collect();
    if js_trim(&cells[0]).is_empty() {
        cells.remove(0);
    }
    if cells.last().is_some_and(|last| js_trim(last).is_empty()) {
        cells.pop();
    }
    if count > 0 {
        if cells.len() > count {
            cells.truncate(count);
        } else {
            while cells.len() < count {
                cells.push(String::new());
            }
        }
    }
    cells.iter().map(|cell| rx("other.slashPipe").replace_all(js_trim(cell), |_| "|".to_string())).collect()
}

fn first_line(s: &str) -> &str {
    s.split('\n').next().unwrap_or("")
}

/// `ye(a)`: numeric character references.
fn decode_references(a: &str) -> String {
    if !rx("other.numericCharacterReference").is_match(a) {
        return a.to_string();
    }
    rx("other.numericCharacterReferenceOrAmpersand").replace_all(a, |caps| {
        let (decimal, hex) = (caps.get(1), caps.get(2));
        if decimal.is_none() && hex.is_none() {
            return "&amp;".to_string();
        }
        let code = match decimal {
            Some(digits) => digits.parse::<u32>().unwrap_or(u32::MAX),
            None => u32::from_str_radix(hex.unwrap_or("0"), 16).unwrap_or(u32::MAX),
        };
        if code == 0 || code > 1_114_111 || (55296..=57343).contains(&code) {
            "\u{FFFD}".to_string()
        } else if code == 38 {
            "&amp;".to_string()
        } else {
            char::from_u32(code).map_or_else(|| "\u{FFFD}".to_string(), |c| c.to_string())
        }
    })
}

/// The last UTF-16 unit of `s` as a char: an astral char is a lone surrogate there, which no pattern matches (U+FFFF).
fn last_unit(s: &str) -> Option<char> {
    s.chars().next_back().map(|c| if c.len_utf16() == 2 { '\u{FFFF}' } else { c })
}

#[derive(Default)]
struct State {
    in_link: bool,
    in_raw_block: bool,
    link_emitted: bool,
    link_paren_possible: bool,
    top: bool,
}

/// `Lexer`.
pub struct Lexer {
    links: HashSet<String>,
    queue: Vec<(String, Shared)>,
    state: State,
}

/// `markdown.lexer(src)`.
pub fn lex(src: &str) -> Vec<Token> {
    let mut lexer = Lexer {
        links: HashSet::new(),
        queue: Vec::new(),
        state: State { link_paren_possible: true, top: true, ..State::default() },
    };
    let src = src.replace("\r\n", "\n").replace('\r', "\n");
    let mut tokens = Vec::new();
    lexer.block_tokens(&src, &mut tokens, false);
    let queue = std::mem::take(&mut lexer.queue);
    for (src, slot) in queue {
        let mut out = std::mem::take(&mut *slot.borrow_mut());
        lexer.inline_tokens(&src, &mut out);
        *slot.borrow_mut() = out;
    }
    tokens
}

fn merge_raw(last: &mut Token, raw: &str, text: &str) {
    if !last.raw.ends_with('\n') {
        last.raw.push('\n');
    }
    last.raw.push_str(raw);
    let own = last.text.get_or_insert_with(String::new);
    own.push('\n');
    own.push_str(text);
}

impl Lexer {
    fn inline(&mut self, src: &str) -> Shared {
        let slot = shared(Vec::new());
        self.queue.push((src.to_string(), Rc::clone(&slot)));
        slot
    }

    // ---------- block ----------

    fn block_tokens(&mut self, src: &str, tokens: &mut Vec<Token>, mut n: bool) {
        let mut e = src;
        let mut guard = usize::MAX;
        while !e.is_empty() {
            if e.len() < guard {
                guard = e.len();
            } else {
                break;
            }
            if let Some(math) = ext::block_math(e) {
                tokens.push(Token::new("blockMath", math.raw.clone()).with_text(math.tex));
                e = &e[math.raw.len()..];
                continue;
            }
            if let Some(token) = self.space(e) {
                e = skip(e, token.raw.len());
                match tokens.last_mut() {
                    Some(last) if token.raw.len() == 1 => last.raw.push('\n'),
                    _ => tokens.push(token),
                }
                continue;
            }
            if let Some(token) = self.code(e) {
                e = skip(e, token.raw.len());
                match tokens.last_mut() {
                    Some(last) if last.kind == "paragraph" || last.kind == "text" => {
                        merge_raw(last, &token.raw, token.text.as_deref().unwrap_or(""));
                        let text = last.text.clone().unwrap_or_default();
                        if let Some(entry) = self.queue.last_mut() {
                            entry.0 = text;
                        }
                    }
                    _ => tokens.push(token),
                }
                continue;
            }
            if let Some(token) = self.fences(e) {
                e = skip(e, token.raw.len());
                tokens.push(token);
                continue;
            }
            if let Some(token) = self.heading(e) {
                e = skip(e, token.raw.len());
                tokens.push(token);
                continue;
            }
            if let Some(token) = self.hr(e) {
                e = skip(e, token.raw.len());
                tokens.push(token);
                continue;
            }
            if let Some(token) = self.blockquote(e) {
                e = skip(e, token.raw.len());
                tokens.push(token);
                continue;
            }
            if let Some(token) = self.list(e) {
                e = skip(e, token.raw.len());
                tokens.push(token);
                continue;
            }
            if let Some(token) = self.html(e) {
                e = skip(e, token.raw.len());
                tokens.push(token);
                continue;
            }
            if let Some(token) = self.def(e) {
                e = skip(e, token.raw.len());
                match tokens.last_mut() {
                    Some(last) if last.kind == "paragraph" || last.kind == "text" => {
                        // `s.raw += ...; s.text += "\n" + r.raw` (the raw of the definition, not its text).
                        let raw = token.raw.clone();
                        merge_raw(last, &raw, &raw);
                        let text = last.text.clone().unwrap_or_default();
                        if let Some(entry) = self.queue.last_mut() {
                            entry.0 = text;
                        }
                    }
                    _ => {
                        if self.links.insert(token.tag.clone()) {
                            tokens.push(token);
                        }
                    }
                }
                continue;
            }
            if let Some(token) = self.table(e) {
                e = skip(e, token.raw.len());
                tokens.push(token);
                continue;
            }
            if let Some(token) = self.lheading(e) {
                e = skip(e, token.raw.len());
                tokens.push(token);
                continue;
            }
            let mut cut = e;
            let first = e.chars().next().map_or(0, char::len_utf8);
            // `e.slice(1)` of an astral char starts with a lone low surrogate, which `^` alternatives cannot pass:
            // a one-byte stand-in takes its place.
            let astral = e.chars().next().is_some_and(|c| c.len_utf16() == 2);
            let probe = if astral { format!("\u{1}{}", tail(e, first)) } else { tail(e, first).to_string() };
            if let Some(start) = ext::math_block_start(&probe) {
                cut = head(e, if astral { (start + first).saturating_sub(1) } else { start + first });
            }
            if self.state.top
                && let Some(token) = self.paragraph(cut)
            {
                let text = token.text.clone().unwrap_or_default();
                match tokens.last_mut() {
                    Some(last) if n && last.kind == "paragraph" => {
                        merge_raw(last, &token.raw, &text);
                        self.queue.pop();
                        let merged = last.text.clone().unwrap_or_default();
                        if let Some(entry) = self.queue.last_mut() {
                            entry.0 = merged;
                        }
                    }
                    _ => tokens.push(token.clone()),
                }
                n = cut.len() != e.len();
                e = skip(e, token.raw.len());
                continue;
            }
            if let Some(token) = self.text(e) {
                e = skip(e, token.raw.len());
                match tokens.last_mut() {
                    Some(last) if last.kind == "text" => {
                        merge_raw(last, &token.raw, token.text.as_deref().unwrap_or(""));
                        self.queue.pop();
                        let merged = last.text.clone().unwrap_or_default();
                        if let Some(entry) = self.queue.last_mut() {
                            entry.0 = merged;
                        }
                    }
                    _ => tokens.push(token),
                }
                continue;
            }
            break;
        }
        self.state.top = true;
    }

    fn space(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.newline").exec(src)?;
        (!caps.whole().is_empty()).then(|| Token::new("space", caps.whole()))
    }

    fn code(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.code").exec(src)?;
        let raw = trim_blank_lines(caps.whole());
        let text = rx("other.codeRemoveIndent").replace_all(&raw, |_| String::new());
        Some(Token::new("code", raw).with_text(text))
    }

    fn fences(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.fences").exec(src)?;
        let raw = caps.whole().to_string();
        let text = indent_compensation(&raw, caps.get(3).unwrap_or(""));
        Some(Token::new("code", raw).with_text(text))
    }

    fn heading(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.heading").exec(src)?;
        let mut text = js_trim(caps.get(2).unwrap_or("")).to_string();
        if rx("other.endingHash").is_match(&text) {
            let stripped = rtrim_char(&text, '#').to_string();
            if stripped.is_empty() || rx("other.endingSpaceTabChar").is_match(&stripped) {
                text = js_trim(&stripped).to_string();
            }
        }
        let mut token = Token::new("heading", rtrim_char(caps.whole(), '\n')).with_text(text.clone());
        token.tokens = Some(self.inline(&text));
        Some(token)
    }

    fn hr(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.hr").exec(src)?;
        Some(Token::new("hr", rtrim_char(caps.whole(), '\n')))
    }

    fn blockquote(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.blockquote").exec(src)?;
        let whole = rtrim_char(caps.whole(), '\n');
        let mut lines: Vec<String> = whole.split('\n').map(str::to_string).collect();
        let mut raw = String::new();
        let mut text = String::new();
        let mut out: Vec<Token> = Vec::new();
        while !lines.is_empty() {
            let mut taken = Vec::new();
            let mut seen = false;
            let mut used = 0;
            while used < lines.len() {
                if rx("other.blockquoteStart").is_match(&lines[used]) {
                    taken.push(lines[used].clone());
                    seen = true;
                } else if !seen {
                    taken.push(lines[used].clone());
                } else {
                    break;
                }
                used += 1;
            }
            lines.drain(..used);
            let joined = taken.join("\n");
            let stripped = {
                let step = rx("other.blockquoteSetextReplace").replace_all(&joined, |caps| format!("\n    {}", caps.get(1).unwrap_or("")));
                rx("other.blockquoteSetextReplace2").replace_all(&step, |_| String::new())
            };
            raw = if raw.is_empty() { joined.clone() } else { format!("{raw}\n{joined}") };
            text = if text.is_empty() { stripped.clone() } else { format!("{text}\n{stripped}") };
            let top = self.state.top;
            self.state.top = true;
            self.block_tokens(&stripped, &mut out, true);
            self.state.top = top;
            if lines.is_empty() {
                break;
            }
            let last_kind = out.last().map(|token| token.kind);
            if matches!(last_kind, Some("code" | "heading" | "hr" | "html")) {
                break;
            }
            if last_kind == Some("blockquote") {
                let last = out.last().cloned()?;
                let rest = lines.join("\n");
                let combined = format!("{}\n{}", last.raw, rx("other.blockquoteSetextReplace2").replace_all(&rest, |_| String::new()));
                let merged = self.blockquote(&combined)?;
                let after = tail(&combined, merged.raw.len());
                let leftover = after.strip_prefix('\n').unwrap_or(after).to_string();
                let leftover_lines = if leftover.is_empty() { 0 } else { leftover.split('\n').count() };
                let kept: Vec<String> = if leftover_lines > 0 { lines[..lines.len().saturating_sub(leftover_lines)].to_vec() } else { lines.clone() };
                if !kept.is_empty() {
                    raw = format!("{raw}\n{}", kept.join("\n"));
                }
                let last_text = last.text.clone().unwrap_or_default();
                text = format!("{}{}", head(&text, text.len().saturating_sub(last_text.len())), merged.text.clone().unwrap_or_default());
                *out.last_mut()? = merged;
                break;
            } else if last_kind == Some("list") {
                let last = out.last().cloned()?;
                let combined = format!("{}\n{}", last.raw, lines.join("\n"));
                let list = self.list(&combined)?;
                raw = format!("{}{}", head(&raw, raw.len().saturating_sub(last.raw.len())), list.raw);
                text = format!("{}{}", head(&text, text.len().saturating_sub(last.raw.len())), list.raw);
                let rest = tail(&combined, list.raw.len()).to_string();
                *out.last_mut()? = list;
                lines = rest.split('\n').map(str::to_string).collect();
                continue;
            }
        }
        let mut token = Token::new("blockquote", raw).with_text(text);
        token.tokens = Some(shared(out));
        Some(token)
    }

    fn list(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.list").exec(src)?;
        let whole = src;
        let mut e = src.to_string();
        let consumed = |e: &str| whole.len() - e.len();
        let mut bull = js_trim(caps.get(1).unwrap_or("")).to_string();
        let ordered = bull.chars().count() > 1;
        let mut list = Token::new("list", "");
        list.loose = false;
        bull = if ordered { format!("\\d{{1,9}}\\{}", bull.chars().last().unwrap_or('.')) } else { format!("\\{bull}") };
        let item_re = list_item_regex(&bull);
        let mut blank_seen = false;
        let mut caps_opt = Some(caps.get(0).map(str::to_string));
        let _ = &mut caps_opt;
        while !e.is_empty() {
            let mut skipped = false;
            let mut d = String::new();
            let Some(item) = item_re.exec(&e) else { break };
            if rx("block.hr").is_match(&e) {
                break;
            }
            let start = consumed(&e);
            let matched = item.whole().len();
            let bullet_len = item.get(1).map_or(0, utf16_len);
            let rest_of_line = first_line(item.get(2).unwrap_or("")).to_string();
            e = tail(&e, matched).to_string();
            let mut line = rx("other.leadingSpaceTab").replace_first(&rest_of_line, |m| expand_tabs(m.whole(), bullet_len));
            let mut next_line = first_line(&e).to_string();
            let mut empty = js_trim(&line).is_empty();
            let mut b;
            if empty {
                b = bullet_len + 1;
            } else {
                b = rx("other.nonSpaceChar").exec(&line).map_or(usize::MAX, |m| m.start());
                if b > 4 {
                    b = 1;
                }
                d = slice_units(&line, b).to_string();
                b += bullet_len;
            }
            if empty && rx("other.blankLine").is_match(&next_line) {
                e = e.get(next_line.len() + 1..).unwrap_or("").to_string();
                skipped = true;
            }
            if !skipped {
                let next_bullet = indent_rule("nextBulletRegex", b);
                let hr = indent_rule("hrRegex", b);
                let fences = indent_rule("fencesBeginRegex", b);
                let heading = indent_rule("headingBeginRegex", b);
                let html = indent_rule("htmlBeginRegex", b);
                let quote = indent_rule("blockquoteBeginRegex", b);
                while !e.is_empty() {
                    let he = first_line(&e).to_string();
                    next_line = he.clone();
                    let g = rx("other.leadingSpaceTab").replace_first(&next_line, |m| expand_tabs(m.whole(), 0));
                    if fences.is_match(&next_line)
                        || heading.is_match(&next_line)
                        || html.is_match(&next_line)
                        || quote.is_match(&next_line)
                        || next_bullet.is_match(&next_line)
                        || hr.is_match(&next_line)
                    {
                        break;
                    }
                    let search = rx("other.nonSpaceChar").exec(&g).map(|m| m.start());
                    if search.is_some_and(|at| at >= b) || js_trim(&next_line).is_empty() {
                        d.push('\n');
                        d.push_str(slice_units(&g, b));
                    } else {
                        let spaced = line.replace('\t', "    ");
                        let deep = rx("other.nonSpaceChar").exec(&spaced).is_some_and(|m| m.start() >= 4);
                        if empty || deep || fences.is_match(&line) || heading.is_match(&line) || hr.is_match(&line) {
                            break;
                        }
                        d.push('\n');
                        d.push_str(&next_line);
                    }
                    empty = js_trim(&next_line).is_empty();
                    e = e.get(he.len() + 1..).unwrap_or("").to_string();
                    line = slice_units(&g, b).to_string();
                }
            }
            let raw = tail(head(whole, consumed(&e)), start).to_string();
            if !list.loose {
                if blank_seen {
                    list.loose = true;
                } else if rx("other.doubleBlankLine").is_match(&raw) {
                    blank_seen = true;
                }
            }
            let mut token = Token::new("list_item", raw).with_text(d.clone());
            token.task = rx("other.listIsTask").is_match(&d);
            list.items.push(token);
        }
        let last = list.items.last_mut()?;
        last.raw = js_trim_end(&last.raw).to_string();
        last.text = last.text.as_deref().map(|text| js_trim_end(text).to_string());
        list.raw = js_trim_end(head(whole, consumed(&e))).to_string();
        let mut items = std::mem::take(&mut list.items);
        for item in &mut items {
            self.state.top = false;
            let mut tokens = Vec::new();
            self.block_tokens(item.text.as_deref().unwrap_or(""), &mut tokens, false);
            if !list.loose {
                let spaces: Vec<&Token> = tokens.iter().filter(|token| token.kind == "space").collect();
                list.loose = !spaces.is_empty() && spaces.iter().any(|token| rx("other.anyLine").is_match(&token.raw));
            }
            item.tokens = Some(shared(tokens));
        }
        for item in &mut items {
            let first_kind = item.tokens.as_ref().and_then(|tokens| tokens.borrow().first().map(|token| token.kind));
            if item.task && matches!(first_kind, Some("text" | "paragraph")) {
                let strip = |text: &str| rx("other.listReplaceTask").replace_first(text, |_| String::new());
                item.text = item.text.as_deref().map(strip);
                if let Some(tokens) = &item.tokens {
                    let mut tokens = tokens.borrow_mut();
                    tokens[0].raw = strip(&tokens[0].raw);
                    tokens[0].text = tokens[0].text.as_deref().map(strip);
                }
                for entry in self.queue.iter_mut().rev() {
                    if rx("other.listIsTask").is_match(&entry.0) {
                        entry.0 = strip(&entry.0);
                        break;
                    }
                }
                if let Some(found) = rx("other.listTaskCheckbox").exec(&item.raw) {
                    let checkbox = Token::new("checkbox", format!("{} ", found.whole()));
                    let tokens = item.tokens.clone().unwrap_or_default();
                    let mut tokens = tokens.borrow_mut();
                    if list.loose {
                        let has_inline = matches!(tokens.first().map(|token| token.kind), Some("paragraph" | "text"))
                            && tokens[0].tokens.is_some();
                        if has_inline {
                            tokens[0].raw = format!("{}{}", checkbox.raw, tokens[0].raw);
                            tokens[0].text = Some(format!("{}{}", checkbox.raw, tokens[0].text.clone().unwrap_or_default()));
                            if let Some(inner) = &tokens[0].tokens {
                                inner.borrow_mut().insert(0, checkbox);
                            }
                        } else {
                            let mut paragraph = Token::new("paragraph", checkbox.raw.clone()).with_text(checkbox.raw.clone());
                            paragraph.tokens = Some(shared(vec![checkbox]));
                            tokens.insert(0, paragraph);
                        }
                    } else {
                        tokens.insert(0, checkbox);
                    }
                }
            } else if item.task {
                item.task = false;
            }
        }
        if list.loose {
            for item in &mut items {
                item.loose = true;
                if let Some(tokens) = &item.tokens {
                    for token in tokens.borrow_mut().iter_mut() {
                        if token.kind == "text" {
                            token.kind = "paragraph";
                        }
                    }
                }
            }
        }
        list.items = items;
        Some(list)
    }

    fn html(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.html").exec(src)?;
        let raw = trim_blank_lines(caps.whole());
        Some(Token::new("html", raw.clone()).with_text(raw))
    }

    fn def(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.def").exec(src)?;
        let href = caps.get(2).unwrap_or("");
        if !rx("other.startAngleBracket").is_match(href) && bracket_index(href, '(', ')') != -1 {
            return None;
        }
        let tag = rx("other.multipleSpaceGlobal").replace_all(&label_key(caps.get(1).unwrap_or("")), |_| " ".to_string());
        let mut token = Token::new("def", rtrim_char(caps.whole(), '\n'));
        token.tag = tag;
        Some(token)
    }

    fn table(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.table").exec(src)?;
        let delimiter = caps.get(2).unwrap_or("");
        if !rx("other.tableDelimiter").is_match(delimiter) {
            return None;
        }
        let header = split_cells(caps.get(1).unwrap_or(""), 0);
        let aligns: Vec<String> =
            rx("other.tableAlignChars").replace_all(delimiter, |_| String::new()).split('|').map(str::to_string).collect();
        let body = caps.get(3).unwrap_or("");
        let rows: Vec<String> = if js_trim(body).is_empty() {
            Vec::new()
        } else {
            rx("other.tableRowBlankLine").replace_first(body, |_| String::new()).split('\n').map(str::to_string).collect()
        };
        let mut token = Token::new("table", rtrim_char(caps.whole(), '\n'));
        if header.len() != aligns.len() {
            return None;
        }
        for cell in &header {
            token.header.push(self.inline(cell));
        }
        for row in &rows {
            let cells = split_cells(row, header.len());
            let slots = cells.iter().map(|cell| self.inline(cell)).collect();
            token.rows.push(slots);
        }
        Some(token)
    }

    fn lheading(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.lheading").exec(src)?;
        let text = js_trim(caps.get(1).unwrap_or("")).to_string();
        let mut token = Token::new("heading", rtrim_char(caps.whole(), '\n')).with_text(text.clone());
        token.tokens = Some(self.inline(&text));
        Some(token)
    }

    fn paragraph(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.paragraph").exec(src)?;
        let one = caps.get(1).unwrap_or("");
        let text = one.strip_suffix('\n').unwrap_or(one).to_string();
        let mut token = Token::new("paragraph", caps.whole()).with_text(text.clone());
        token.tokens = Some(self.inline(&text));
        Some(token)
    }

    fn text(&mut self, src: &str) -> Option<Token> {
        let caps = rx("block.text").exec(src)?;
        let mut token = Token::new("text", caps.whole()).with_text(caps.whole());
        token.tokens = Some(self.inline(caps.whole()));
        Some(token)
    }

    // ---------- inline ----------

    fn inline_tokens(&mut self, src: &str, out: &mut Vec<Token>) {
        let possible = self.state.link_paren_possible;
        self.state.link_paren_possible = possible && src.contains(')');
        self.inline_run(src, out);
        self.state.link_paren_possible = possible;
    }

    fn inline_run(&mut self, src: &str, out: &mut Vec<Token>) {
        let mut masked = src.to_string();
        if src.contains('[') {
            let links = self.links.clone();
            masked = mask_reflinks(&masked, &links);
        }
        masked = rx("inline.anyPunctuationOutsideCode").replace_all(&masked, |caps| {
            let whole = caps.whole();
            if caps.get(2).is_some() {
                return "+".repeat(whole.len());
            }
            match caps.get(1) {
                Some(ticks) => {
                    let inner = head(tail(whole, ticks.len()), whole.len().saturating_sub(2 * ticks.len()));
                    format!("{ticks}{}{ticks}", inner.replace('`', "+"))
                }
                None => whole.to_string(),
            }
        });
        masked = rx("inline.blockSkip").replace_all(&masked, |caps| {
            let whole = caps.whole();
            let skipped = caps.get(3).map_or(0, str::len);
            // The groups of the rule: the third one (`(?<!`)()(?<b>...`) is the empty marker, so `u` is group 3.
            format!("{}[{}]", head(whole, skipped), "a".repeat(whole.len().saturating_sub(skipped + 2)))
        });
        let mut e: &str = src;
        let mut prev = String::new();
        let mut keep_prev = false;
        let mut guard = usize::MAX;
        while !e.is_empty() {
            if e.len() < guard {
                guard = e.len();
            } else {
                break;
            }
            if !keep_prev {
                prev.clear();
            }
            keep_prev = false;
            if let Some(token) = self.inline_extension(e) {
                e = skip(e, token.raw.len());
                out.push(token);
                continue;
            }
            if let Some(caps) = rx("inline.escape").exec(e) {
                let token = Token::new("escape", caps.whole()).with_text(caps.get(1).unwrap_or(""));
                e = skip(e, token.raw.len());
                out.push(token);
                continue;
            }
            if let Some(token) = self.tag(e) {
                e = skip(e, token.raw.len());
                out.push(token);
                continue;
            }
            if let Some(token) = self.link(e) {
                e = skip(e, token.raw.len());
                out.push(token);
                continue;
            }
            if let Some(token) = self.reflink(e) {
                e = skip(e, token.raw.len());
                match out.last_mut() {
                    Some(last) if token.kind == "text" && last.kind == "text" => {
                        last.raw.push_str(&token.raw);
                        if let Some(text) = &mut last.text {
                            text.push_str(token.text.as_deref().unwrap_or(""));
                        }
                    }
                    _ => out.push(token),
                }
                continue;
            }
            if let Some(token) = self.em_strong(e, &masked, &prev) {
                e = skip(e, token.raw.len());
                out.push(token);
                continue;
            }
            if let Some(caps) = rx("inline.code").exec(e) {
                let mut text = caps.get(2).unwrap_or("").replace('\n', " ");
                let has_content = rx("other.nonSpaceChar").is_match(&text);
                let padded = rx("other.startingSpaceChar").is_match(&text) && rx("other.endingSpaceChar").is_match(&text);
                if has_content && padded {
                    text = head(tail(&text, 1), text.len().saturating_sub(2)).to_string();
                }
                let token = Token::new("codespan", caps.whole()).with_text(text);
                e = skip(e, token.raw.len());
                out.push(token);
                continue;
            }
            if let Some(caps) = rx("inline.br").exec(e) {
                let token = Token::new("br", caps.whole());
                e = skip(e, token.raw.len());
                out.push(token);
                continue;
            }
            if let Some(token) = self.del(e, &masked, &prev) {
                e = skip(e, token.raw.len());
                out.push(token);
                continue;
            }
            if let Some(caps) = rx("inline.autolink").exec(e) {
                let text = caps.get(1).unwrap_or("").to_string();
                let token = link_token(caps.whole().to_string(), text);
                e = skip(e, token.raw.len());
                out.push(token);
                continue;
            }
            if !self.state.in_link
                && let Some(token) = self.url(e)
            {
                e = skip(e, token.raw.len());
                out.push(token);
                continue;
            }
            let mut cut = e;
            let first = e.chars().next().map_or(0, char::len_utf8);
            let after_first = tail(e, first);
            let mut start = usize::MAX;
            if let Some(at) = after_first.find("@[") {
                start = start.min(at);
            }
            if let Some(at) = ext::math_start(after_first) {
                start = start.min(at);
            }
            if start != usize::MAX {
                cut = head(e, start + first);
            }
            if let Some(caps) = rx("inline.text").exec(cut) {
                let raw = caps.whole();
                let escaped = self.state.in_raw_block;
                let text = if escaped { raw.to_string() } else { decode_references(raw) };
                let token = Token::new("text", raw).with_text(text);
                e = skip(e, raw.len());
                if !raw.ends_with('_') {
                    prev = last_unit(raw).map(String::from).unwrap_or_default();
                }
                keep_prev = true;
                match out.last_mut() {
                    Some(last) if last.kind == "text" => {
                        last.raw.push_str(&token.raw);
                        if let Some(text) = &mut last.text {
                            text.push_str(token.text.as_deref().unwrap_or(""));
                        }
                    }
                    _ => out.push(token),
                }
                continue;
            }
            break;
        }
    }

    /// The extensions of the instance, in the order `marked` tries them: `chatTag`, `inlineMath`.
    fn inline_extension(&mut self, src: &str) -> Option<Token> {
        if let Some(found) = ext::attachment_at(src) {
            let (marker, name) = found;
            return Some(Token::new("chatTag", marker).with_text(name));
        }
        if let Some((end, kind, name)) = ext::tag_at_start(src) {
            let text = if kind == "quote" { format!("\u{201c}{name}\u{201d}") } else { ext::expand_tag(&kind, &name) };
            return Some(Token::new("chatTag", &src[..end]).with_text(text));
        }
        let math = ext::inline_math(src)?;
        Some(Token::new("inlineMath", math.raw).with_text(math.tex))
    }

    fn tag(&mut self, src: &str) -> Option<Token> {
        let caps = rx("inline.tag").exec(src)?;
        let raw = caps.whole();
        if !self.state.in_link && rx("other.startATag").is_match(raw) {
            self.state.in_link = true;
        } else if self.state.in_link && rx("other.endATag").is_match(raw) {
            self.state.in_link = false;
        }
        if !self.state.in_raw_block && rx("other.startPreScriptTag").is_match(raw) {
            self.state.in_raw_block = true;
        } else if self.state.in_raw_block && rx("other.endPreScriptTag").is_match(raw) {
            self.state.in_raw_block = false;
        }
        Some(Token::new("html", raw).with_text(raw))
    }

    fn link(&mut self, src: &str) -> Option<Token> {
        if let Some(spaced) = super::spaced::spaced_file_link(src)
            && let Some(token) = self.written_link(&spaced.written)
        {
            return Some(Token { raw: spaced.raw.to_string(), ..token });
        }
        self.written_link(src)
    }

    fn written_link(&mut self, src: &str) -> Option<Token> {
        if !self.state.link_paren_possible {
            return None;
        }
        let caps = rx("inline.link").exec(src)?;
        let offset = if caps.whole().starts_with('!') { 2 } else { 1 };
        if in_text_html(src, caps.get(1).unwrap_or(""), offset) {
            return None;
        }
        let mut raw = caps.whole().to_string();
        let mut target = caps.get(2).unwrap_or("").to_string();
        let trimmed = js_trim(&target).to_string();
        if rx("other.startAngleBracket").is_match(&trimmed) {
            if !rx("other.endAngleBracket").is_match(&trimmed) {
                return None;
            }
            let stripped = rtrim_char(head(&trimmed, trimmed.len().saturating_sub(1)), '\\');
            if (trimmed.len() - stripped.len()).is_multiple_of(2) {
                return None;
            }
        } else {
            let at = bracket_index(&target, '(', ')');
            if at == -2 {
                return None;
            }
            if at > -1 {
                let at = at as usize;
                // The cut is the byte offset of the target in `raw`, plus the closing paren (`at`) and itself.
                let target_start = caps.group_start(2).map_or(0, |g| g.saturating_sub(caps.start()));
                let cut = target_start + at + 1;
                target = head(&target, at).to_string();
                raw = js_trim(head(&raw, cut)).to_string();
            }
        }
        let _ = target;
        let text = caps.get(1).unwrap_or("").to_string();
        self.link_token(&raw, &text)
    }

    /// `Se(...)`: the link or image token with its inline tokens.
    fn link_token(&mut self, raw: &str, text: &str) -> Option<Token> {
        let text = rx("other.outputLinkReplace").replace_all(text, |caps| caps.get(1).unwrap_or("").to_string());
        let image = raw.starts_with('!');
        let (in_link, emitted, raw_block) = (self.state.in_link, self.state.link_emitted, self.state.in_raw_block);
        self.state.in_link = true;
        self.state.link_emitted = false;
        let mut inner = Vec::new();
        self.inline_tokens(&text, &mut inner);
        let now_emitted = self.state.link_emitted;
        self.state.link_emitted = emitted;
        self.state.in_link = in_link;
        if !image {
            if now_emitted {
                self.state.in_raw_block = raw_block;
                return None;
            }
            self.state.link_emitted = true;
        }
        let mut token = Token::new(if image { "image" } else { "link" }, raw).with_text(text);
        token.tokens = Some(shared(inner));
        Some(token)
    }

    fn reflink(&mut self, src: &str) -> Option<Token> {
        let caps = rx("inline.reflink").exec(src).or_else(|| rx("inline.nolink").exec(src))?;
        let offset = if caps.whole().starts_with('!') { 2 } else { 1 };
        if in_text_html(src, caps.get(1).unwrap_or(""), offset) {
            return None;
        }
        let label = caps.truthy(2).or(caps.get(1)).unwrap_or("");
        let key = label_key(&rx("other.multipleSpaceGlobal").replace_all(label, |_| " ".to_string()));
        if !self.links.contains(&key) {
            let first = caps.whole().chars().next().map(String::from).unwrap_or_default();
            return Some(Token::new("text", first.clone()).with_text(first));
        }
        let (raw, text) = (caps.whole().to_string(), caps.get(1).unwrap_or("").to_string());
        self.link_token(&raw, &text)
    }

    fn em_strong(&mut self, e: &str, masked: &str, prev: &str) -> Option<Token> {
        let ldelim = rx("inline.emStrongLDelim").exec(e)?;
        let any = (1..=4).any(|index| ldelim.truthy(index).is_some());
        if !any || (ldelim.truthy(4).is_some() && rx("other.unicodeAlphaNumeric").is_match(prev)) {
            return None;
        }
        let left = ldelim.truthy(1).or(ldelim.truthy(3)).unwrap_or("");
        if !(left.is_empty() || prev.is_empty() || rx("inline.punctuation").is_match(prev)) {
            return None;
        }
        // Not (`!(i[1] || i[3] || "")`): the first part holds when there is no punctuation after the delimiter.
        let whole = ldelim.whole();
        let o = whole.chars().count() - 1;
        let first = whole.chars().next().unwrap_or('*');
        let first_text = first.to_string();
        let same = prev == first_text;
        let right = if first == '*' { rx("inline.emStrongRDelimAst") } else { rx("inline.emStrongRDelimUnd") };
        let from = masked.len().saturating_sub(e.len().saturating_sub(o));
        let tail = tail(masked, from);
        let mut position = 0;
        let mut open = o as isize;
        let mut carry = 0isize;
        while let Some(found) = right.exec_from(tail, position) {
            position = found.end().max(found.start() + 1);
            let delimiter = (1..=6).find_map(|index| found.truthy(index));
            let Some(delimiter) = delimiter else { continue };
            let mut len = delimiter.chars().count() as isize;
            if found.truthy(3).is_some() || found.truthy(4).is_some() {
                open += len;
                continue;
            } else if found.truthy(5).is_some() || found.truthy(6).is_some() {
                let o = o as isize;
                if o % 3 != 0 && (o + len) % 3 == 0 {
                    carry += len;
                    continue;
                }
                if same {
                    break;
                }
            }
            open -= len;
            if open > 0 {
                continue;
            }
            len = len.min(len + open + carry);
            let k = found.whole().chars().next().map_or(0, char::len_utf8);
            let end = o + found.start() + k + len as usize;
            let raw = e.get(..end)?.to_string();
            if (o as isize).min(len) % 2 != 0 {
                let inner = raw.get(1..raw.len() - 1)?.to_string();
                return Some(self.wrap("em", raw, inner));
            }
            let inner = raw.get(2..raw.len() - 2)?.to_string();
            return Some(self.wrap("strong", raw, inner));
        }
        None
    }

    fn wrap(&mut self, kind: &'static str, raw: String, inner: String) -> Token {
        let mut tokens = Vec::new();
        self.inline_tokens(&inner, &mut tokens);
        let mut token = Token::new(kind, raw).with_text(inner);
        token.tokens = Some(shared(tokens));
        token
    }

    fn del(&mut self, e: &str, masked: &str, prev: &str) -> Option<Token> {
        let ldelim = rx("inline.delLDelim").exec(e)?;
        let left = ldelim.truthy(1).unwrap_or("");
        if !(left.is_empty() || prev.is_empty() || rx("inline.punctuation").is_match(prev)) {
            return None;
        }
        let o = ldelim.whole().chars().count() - 1;
        let from = masked.len().saturating_sub(e.len().saturating_sub(o));
        let tail = tail(masked, from);
        let right = rx("inline.delRDelim");
        let mut position = 0;
        let mut open = o as isize;
        while let Some(found) = right.exec_from(tail, position) {
            position = found.end().max(found.start() + 1);
            let Some(delimiter) = (1..=6).find_map(|index| found.truthy(index)) else { continue };
            let mut len = delimiter.chars().count() as isize;
            if len != o as isize {
                continue;
            }
            if found.truthy(3).is_some() || found.truthy(4).is_some() {
                open += len;
                continue;
            }
            open -= len;
            if open > 0 {
                continue;
            }
            len = len.min(len + open);
            let k = found.whole().chars().next().map_or(0, char::len_utf8);
            let end = o + found.start() + k + len as usize;
            let raw = e.get(..end)?.to_string();
            let inner = raw.get(o..raw.len() - o)?.to_string();
            return Some(self.wrap("del", raw, inner));
        }
        None
    }

    fn url(&mut self, src: &str) -> Option<Token> {
        let caps = rx("inline.url").exec(src)?;
        let mut raw = caps.whole().to_string();
        if caps.get(2) != Some("@") {
            loop {
                let before = raw.clone();
                raw = rx("inline._backpedal").exec(&raw).map(|found| found.whole().to_string()).unwrap_or_default();
                if before == raw {
                    break;
                }
            }
        }
        Some(link_token(raw.clone(), raw))
    }
}

fn link_token(raw: String, text: String) -> Token {
    let mut token = Token::new("link", raw).with_text(text.clone());
    token.tokens = Some(shared(vec![Token::new("text", text.clone()).with_text(text)]));
    token
}

/// `_e(a, e, t, n)`: a link text that holds a tag or autolink that runs past its end.
fn in_text_html(src: &str, text: &str, offset: usize) -> bool {
    if !text.contains('<') {
        return false;
    }
    let mut at = 0;
    while at < text.len() {
        let c = tail(text, at).chars().next().unwrap_or('\0');
        let width = c.len_utf8();
        if c == '\\' {
            at += width + tail(text, at + width).chars().next().map_or(0, char::len_utf8);
            continue;
        }
        if c == '`'
            && let Some(code) = rx("inline.code").exec(tail(text, at))
        {
            at += code.whole().len();
            continue;
        }
        if c != '<' {
            at += width;
            continue;
        }
        let rest = src.get(offset + at..).unwrap_or("");
        if let Some(found) = rx("inline.tag").exec(rest).or_else(|| rx("inline.autolink").exec(rest)) {
            if found.whole().len() > text.len() - at {
                return true;
            }
            at += found.whole().len();
            continue;
        }
        at += width;
    }
    false
}

/// `Lt(raw, text, rules)`: the indent of the fence is taken off the code.
fn indent_compensation(raw: &str, text: &str) -> String {
    let Some(found) = rx("other.indentCodeCompensation").exec(raw) else { return text.to_string() };
    let indent = utf16_len(found.get(1).unwrap_or(""));
    text.split('\n')
        .map(|line| match rx("other.beginningSpace").exec(line) {
            None => line.to_string(),
            Some(space) => slice_units(line, utf16_len(space.whole()).min(indent)).to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The first replacement of `#e`: reference links that exist are masked.
fn mask_reflinks(src: &str, links: &HashSet<String>) -> String {
    fn mask(found: &str, links: &HashSet<String>) -> String {
        let bracket = found.rfind('[').unwrap_or(0);
        let inner = head(tail(found, bracket + 1), found.len().saturating_sub(bracket + 2));
        if !links.contains(&label_key(inner)) {
            return found.to_string();
        }
        if bracket > 1 && !found.starts_with('!') {
            let outer = head(tail(found, 1), bracket.saturating_sub(2));
            if link_in_text(outer, links) {
                let masked = rx("inline.reflinkSearch").replace_all(outer, |caps| mask(caps.whole(), links));
                return format!("[{masked}][{}]", "a".repeat(found.len() - bracket - 2));
            }
        }
        format!("[{}]", "a".repeat(found.len() - 2))
    }
    fn link_in_text(text: &str, links: &HashSet<String>) -> bool {
        if !text.contains('[') {
            return false;
        }
        for found in rx("inline.blockSkip").all(text) {
            let before = head(text, found.start()).chars().next_back();
            if rx("inline.link").is_match(found.whole()) && before != Some('!') {
                return true;
            }
        }
        for found in rx("inline.reflinkSearch").all(text) {
            let whole = found.whole();
            let bracket = whole.rfind('[').unwrap_or(0);
            if !(whole.starts_with('!') || !links.contains(&label_key(head(tail(whole, bracket + 1), whole.len().saturating_sub(bracket + 2)))))
                && !(bracket > 1 && link_in_text(head(tail(whole, 1), bracket.saturating_sub(2)), links))
            {
                return true;
            }
        }
        false
    }
    rx("inline.reflinkSearch").replace_all(src, |caps| mask(caps.whole(), links))
}

// ---------- plain text (markdown-preview-text.ts) ----------

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.len_utf16() == 1 && rx("other.unicodeAlphaNumeric").is_match(&c.to_string()))
}

fn inline_text(tokens: &[Token], line_break: &str) -> String {
    let mut text = String::new();
    for (index, token) in tokens.iter().enumerate() {
        let after = tokens.get(index + 1).map_or("", |next| next.raw.as_str());
        let intraword = token.kind == "em"
            && token.raw.starts_with('*')
            && (is_word(text.chars().next_back()) || is_word(after.chars().next()));
        text.push_str(&if intraword { token.raw.clone() } else { plain_text(token, line_break) });
    }
    text
}

/// `plainText(token, lineBreak)`.
pub fn plain_text(token: &Token, line_break: &str) -> String {
    match token.kind {
        "space" | "hr" | "def" | "checkbox" => return String::new(),
        "br" => return line_break.to_string(),
        "html" => {
            static TAG: OnceLock<Re> = OnceLock::new();
            return TAG.get_or_init(|| Re::new(r"<[^>]*>", "gu")).replace_all(&token.raw, |_| " ".to_string());
        }
        "list" => return token.items.iter().map(|item| plain_text(item, " ")).collect::<Vec<_>>().join(" "),
        "blockquote" | "list_item" => {
            return token.children().iter().map(|child| plain_text(child, " ")).collect::<Vec<_>>().join(" ");
        }
        "table" => {
            let cells = token.header.iter().chain(token.rows.iter().flatten());
            return cells.map(|cell| inline_text(&cell.borrow(), " ")).collect::<Vec<_>>().join(" ");
        }
        _ => {}
    }
    if let Some(tokens) = &token.tokens {
        return inline_text(&tokens.borrow(), line_break);
    }
    token.text.clone().unwrap_or_else(|| token.raw.clone())
}

/// The token tree as the recorder writes it (`skeleton` in `tools/record-markdown-preview.ts`): `t` type, `r` raw, `x`
/// text, `c` tokens, `i` items, `h` header cells, `w` rows. Used by the parity test.
pub fn skeleton(token: &Token) -> serde_json::Value {
    use serde_json::{Map, Value, json};
    let list = |tokens: &[Token]| Value::Array(tokens.iter().map(skeleton).collect());
    let mut out = Map::new();
    out.insert("t".into(), json!(token.kind));
    out.insert("r".into(), json!(token.raw));
    if let Some(text) = &token.text {
        out.insert("x".into(), json!(text));
    }
    if let Some(tokens) = &token.tokens {
        out.insert("c".into(), list(&tokens.borrow()));
    }
    if token.kind == "list" {
        out.insert("i".into(), list(&token.items));
    }
    if token.kind == "table" {
        out.insert("h".into(), Value::Array(token.header.iter().map(|cell| list(&cell.borrow())).collect()));
        let rows = token.rows.iter().map(|row| Value::Array(row.iter().map(|cell| list(&cell.borrow())).collect()));
        out.insert("w".into(), Value::Array(rows.collect()));
    }
    Value::Object(out)
}
