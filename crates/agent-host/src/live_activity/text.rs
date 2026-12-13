//! `liveActivityMarkdown(source, limit)` (`packages/team-client/src/live-activity-text.ts`): a message as one line of
//! the small Markdown that the Live Activity shows (bold, strike, code), math as Unicode, cut at `limit` visible
//! characters with the open marks closed.
use crate::channels::markdown::ext::{inline_math, math_start};
use crate::channels::markdown::re::Re;
use std::sync::LazyLock;

macro_rules! re {
    ($name:ident, $source:expr, $flags:expr) => {
        static $name: LazyLock<Re> = LazyLock::new(|| Re::new($source, $flags));
    };
}

re!(FENCE_OPEN, r"^\s{0,3}(`{3,}(?!.*`)|~{3,})\s*([\w-]*)", "u");
re!(RULE, r"^(?:[-*_]\s*){3,}$", "u");
re!(TABLE_RULE, r"^\|?(?:\s*:?-{3,}:?\s*\|)+\s*:?-{3,}:?\s*\|?$", "u");
re!(HEADING, r"^#{1,6}\s+(.*?)(?:\s+#+)?$", "u");
re!(QUOTE, r"^(?:>\s?)+", "u");
re!(TASK, r"^[-*+]\s+\[([ xX])\]\s+", "u");
re!(BULLET, r"^[-*+]\s+", "u");
re!(TABLE_EDGE, r"^\||\|$", "gu");
re!(BACKTICKS, r"`+", "u");
re!(SPACES, r"\s+", "gu");
re!(BREAK, r"<br\s*\/?>", "giu");
re!(AUTOLINK, r"<(https?:\/\/[^>]+)>", "gu");
re!(TAG, r"<\/?[A-Za-z][^>]*>", "gu");
re!(IMAGE, r"!\[([^\]]*)\]\([^)]*\)", "gu");
re!(LINK, r"\[([^\]]+)\]\([^)]*\)", "gu");
re!(UNDERSCORE_BOLD, r"__(?=\S)(.+?)(?<=\S)__", "gu");
re!(ESCAPED, r"\\(.)", "gu");
re!(MARKS, r"\*\*|~~|`+", "gu");
re!(FRACTION, r"\\(?:[dt]?frac|cfrac)\s*\{([^{}]*)\}\s*\{([^{}]*)\}", "gu");
re!(ROOT_N, r"\\sqrt\s*\[([^\]]*)\]\s*\{([^{}]*)\}", "gu");
re!(ROOT, r"\\sqrt\s*\{([^{}]*)\}", "gu");
re!(DOUBLE_STRUCK_RE, r"\\mathbb\s*\{([A-Za-z])\}", "gu");
re!(
    STYLED,
    r"\\(?:text|textrm|textbf|textit|mathrm|mathbf|mathit|mathsf|mathtt|mathcal|operatorname|boldsymbol)\s*\{([^{}]*)\}",
    "gu"
);
re!(COMMAND, r"\\([A-Za-z]+)", "gu");
re!(LINE_BREAK, r"\\\\", "gu");
re!(THIN_SPACE, r"\\[,;:! ]", "gu");
re!(ESCAPED_SYMBOL, r"\\([$%&#_{}])", "gu");
re!(SUP_GROUP, r"\^\s*\{([^{}]*)\}", "gu");
re!(SUB_GROUP, r"_\s*\{([^{}]*)\}", "gu");
re!(SUP_ONE, r"\^\s*([^\s{}])", "gu");
re!(SUB_ONE, r"_\s*([^\s{}])", "gu");
re!(BRACES, r"[{}]", "gu");
re!(GROUP_SIGN, r"[\s+\-−=·×/]", "u");

/// `liveActivityMarkdown(source, limit)`.
pub fn markdown(source: &str, limit: usize) -> String {
    truncate(&inline_text(&block_text(source)), limit)
}

struct Fence {
    marker: String,
    math: bool,
    lines: Vec<String>,
}

fn trim(text: &str) -> &str {
    codebot_runtime::js_text::js_trim(text)
}

fn block_text(source: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut fence: Option<Fence> = None;
    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.split('\n') {
        if fence.is_none()
            && let Some(opening) = FENCE_OPEN.exec(line)
            && let Some(marker) = opening.truthy(1)
        {
            fence = Some(Fence { marker: marker.to_string(), math: opening.get(2) == Some("math"), lines: Vec::new() });
            continue;
        }
        if let Some(open) = &mut fence {
            if trim(line).starts_with(open.marker.as_str()) {
                parts.push(fence_text(open));
                fence = None;
            } else {
                open.lines.push(trim(line).to_string());
            }
            continue;
        }
        let text = block_line(line);
        if !text.is_empty() {
            parts.push(text);
        }
    }
    if let Some(open) = &fence {
        parts.push(fence_text(open));
    }
    parts.join(" ")
}

fn fence_text(fence: &Fence) -> String {
    let content = fence.lines.iter().filter(|line| !line.is_empty()).cloned().collect::<Vec<_>>().join(" ");
    if content.is_empty() {
        return String::new();
    }
    if fence.math { escape(&tex_to_unicode(&content)) } else { code_span(&content) }
}

fn block_line(line: &str) -> String {
    let text = trim(line);
    if text.is_empty() || RULE.is_match(text) || TABLE_RULE.is_match(text) {
        return String::new();
    }
    if let Some(heading) = HEADING.exec(text)
        && let Some(title) = heading.truthy(1)
    {
        return format!("**{}**", title.replace("**", ""));
    }
    let text = QUOTE.replace_first(text, |_| String::new());
    if let Some(task) = TASK.exec(&text) {
        let mark = if task.get(1) == Some(" ") { "☐" } else { "☑" };
        return format!("{mark} {}", &text[task.end()..]);
    }
    let text = BULLET.replace_first(&text, |_| "• ".to_string());
    if text.starts_with('|') {
        let inner = TABLE_EDGE.replace_all(&text, |_| String::new());
        return inner.split('|').map(trim).filter(|cell| !cell.is_empty()).collect::<Vec<_>>().join(" · ");
    }
    text
}

fn inline_text(source: &str) -> String {
    let mut result = String::new();
    let mut rest = source;
    while !rest.is_empty() {
        let code = BACKTICKS.exec(rest);
        let math = math_start(rest);
        let next = code.as_ref().map_or(rest.len(), |code| code.start()).min(math.unwrap_or(rest.len()));
        result.push_str(&inline_marks(&rest[..next]));
        rest = &rest[next..];
        if rest.is_empty() {
            break;
        }
        if let Some(code) = code.filter(|code| code.start() == next) {
            let run = code.whole().to_string();
            if let Some(end) = rest[run.len()..].find(run.as_str()).map(|at| at + run.len())
                && end > 0
            {
                result.push_str(&rest[..end + run.len()]);
                rest = &rest[end + run.len()..];
                continue;
            }
        } else if let Some(found) = inline_math(rest) {
            result.push_str(&escape(&tex_to_unicode(&found.tex)));
            rest = &rest[found.raw.len()..];
            continue;
        }
        let first = rest.chars().next().map_or(0, char::len_utf8);
        result.push_str(&escape(&rest[..first]));
        rest = &rest[first..];
    }
    trim(&SPACES.replace_all(&result, |_| " ".to_string())).to_string()
}

fn inline_marks(text: &str) -> String {
    let text = BREAK.replace_all(text, |_| " ".to_string());
    let text = AUTOLINK.replace_all(&text, |caps| caps.get(1).unwrap_or_default().to_string());
    let text = TAG.replace_all(&text, |_| String::new());
    let text = IMAGE.replace_all(&text, |caps| caps.get(1).unwrap_or_default().to_string());
    let text = LINK.replace_all(&text, |caps| caps.get(1).unwrap_or_default().to_string());
    UNDERSCORE_BOLD.replace_all(&text, |caps| format!("**{}**", caps.get(1).unwrap_or_default()))
}

fn code_span(content: &str) -> String {
    if content.contains('`') { format!("`` {content} ``") } else { format!("`{content}`") }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '\\' | '*' | '_' | '`' | '~' | '[' | ']') {
            out.push('\\');
        }
        out.push(character);
    }
    out
}

fn truncate(text: &str, limit: usize) -> String {
    if visible_length(text) <= limit {
        return text.to_string();
    }
    let mut marks: Vec<&str> = Vec::new();
    let mut visible = 0usize;
    let mut index = 0usize;
    let bytes = text.as_bytes();
    while index < text.len() && visible + 1 < limit {
        let rest = &text[index..];
        let character = rest.chars().next().unwrap_or_default();
        if character == '\\' && index + 1 < text.len() {
            let next = rest[1..].chars().next().map_or(1, char::len_utf8);
            index += 1 + next;
            visible += 1;
            continue;
        }
        let run_length = rest.bytes().take_while(|byte| *byte == b'`').count();
        if run_length > 0 {
            let run = &rest[..run_length];
            if let Some(found) = text[index + run_length..].find(run) {
                let end = index + run_length + found;
                if end > 0 {
                    let content: Vec<char> = text[index + run_length..end].chars().collect();
                    let room = limit - 1 - visible;
                    if content.len() > room {
                        let kept: String = content[..room].iter().collect();
                        return format!("{}{kept}{run}…{}", &text[..index + run_length], closing(&marks));
                    }
                    visible += content.len();
                    index = end + run_length;
                    continue;
                }
            }
        }
        let mark = if rest.starts_with("**") {
            Some("**")
        } else if rest.starts_with("~~") {
            Some("~~")
        } else if bytes[index] == b'*' {
            Some("*")
        } else {
            None
        };
        if let Some(mark) = mark {
            if marks.last() == Some(&mark) {
                marks.pop();
            } else {
                marks.push(mark);
            }
            index += mark.len();
            continue;
        }
        index += character.len_utf8();
        visible += 1;
    }
    format!("{}…{}", codebot_runtime::js_text::js_trim_end(&text[..index]), closing(&marks))
}

fn closing(marks: &[&str]) -> String {
    marks.iter().rev().copied().collect()
}

fn visible_length(text: &str) -> usize {
    let plain = ESCAPED.replace_all(text, |caps| caps.get(1).unwrap_or_default().to_string());
    let plain = MARKS.replace_all(&plain, |_| String::new());
    plain.chars().filter(|character| *character != '*').count()
}

fn tex_to_unicode(tex: &str) -> String {
    let mut text = tex.to_string();
    for _ in 0..4 {
        text = FRACTION.replace_all(&text, |caps| {
            format!("{}/{}", grouped(caps.get(1).unwrap_or_default()), grouped(caps.get(2).unwrap_or_default()))
        });
        text = ROOT_N.replace_all(&text, |caps| {
            format!("{}√{}", script(caps.get(1).unwrap_or_default(), SUPERSCRIPT, "^"), grouped(caps.get(2).unwrap_or_default()))
        });
        text = ROOT.replace_all(&text, |caps| format!("√{}", grouped(caps.get(1).unwrap_or_default())));
        text = DOUBLE_STRUCK_RE.replace_all(&text, |caps| {
            let letter = caps.get(1).unwrap_or_default();
            lookup(DOUBLE_STRUCK, letter).unwrap_or(letter).to_string()
        });
        text = STYLED.replace_all(&text, |caps| caps.get(1).unwrap_or_default().to_string());
    }
    text = COMMAND.replace_all(&text, |caps| {
        let name = caps.get(1).unwrap_or_default();
        lookup(SYMBOLS, name).unwrap_or(name).to_string()
    });
    text = LINE_BREAK.replace_all(&text, |_| " ".to_string());
    text = THIN_SPACE.replace_all(&text, |_| " ".to_string());
    text = ESCAPED_SYMBOL.replace_all(&text, |caps| caps.get(1).unwrap_or_default().to_string());
    for _ in 0..2 {
        text = SUP_GROUP.replace_all(&text, |caps| script(caps.get(1).unwrap_or_default(), SUPERSCRIPT, "^"));
        text = SUB_GROUP.replace_all(&text, |caps| script(caps.get(1).unwrap_or_default(), SUBSCRIPT, "_"));
    }
    text = SUP_ONE.replace_all(&text, |caps| script(caps.get(1).unwrap_or_default(), SUPERSCRIPT, "^"));
    text = SUB_ONE.replace_all(&text, |caps| script(caps.get(1).unwrap_or_default(), SUBSCRIPT, "_"));
    text = BRACES.replace_all(&text, |_| String::new());
    text = SPACES.replace_all(&text, |_| " ".to_string());
    trim(&text).to_string()
}

fn grouped(value: &str) -> String {
    let text = trim(value);
    if text.chars().count() > 1 && GROUP_SIGN.is_match(text) { format!("({text})") } else { text.to_string() }
}

fn script(value: &str, table: &[(&str, &str)], mark: &str) -> String {
    let value = trim(value);
    let characters: Vec<String> = value.chars().map(String::from).collect();
    if !characters.is_empty() && characters.iter().all(|character| lookup(table, character).is_some()) {
        return characters.iter().filter_map(|character| lookup(table, character)).collect();
    }
    if characters.len() == 1 { format!("{mark}{value}") } else { format!("{mark}({value})") }
}

fn lookup<'a>(table: &[(&str, &'a str)], key: &str) -> Option<&'a str> {
    table.iter().find(|(name, _)| *name == key).map(|(_, value)| *value)
}

const SUPERSCRIPT: &[(&str, &str)] = &[
    ("0", "⁰"), ("1", "¹"), ("2", "²"), ("3", "³"), ("4", "⁴"), ("5", "⁵"), ("6", "⁶"), ("7", "⁷"), ("8", "⁸"),
    ("9", "⁹"), ("+", "⁺"), ("-", "⁻"), ("−", "⁻"), ("=", "⁼"), ("(", "⁽"), (")", "⁾"), ("a", "ᵃ"), ("b", "ᵇ"),
    ("c", "ᶜ"), ("d", "ᵈ"), ("e", "ᵉ"), ("f", "ᶠ"), ("g", "ᵍ"), ("h", "ʰ"), ("i", "ⁱ"), ("j", "ʲ"), ("k", "ᵏ"),
    ("l", "ˡ"), ("m", "ᵐ"), ("n", "ⁿ"), ("o", "ᵒ"), ("p", "ᵖ"), ("r", "ʳ"), ("s", "ˢ"), ("t", "ᵗ"), ("u", "ᵘ"),
    ("v", "ᵛ"), ("w", "ʷ"), ("x", "ˣ"), ("y", "ʸ"), ("z", "ᶻ"), ("T", "ᵀ"), ("′", "′"), ("*", "*"),
];

const SUBSCRIPT: &[(&str, &str)] = &[
    ("0", "₀"), ("1", "₁"), ("2", "₂"), ("3", "₃"), ("4", "₄"), ("5", "₅"), ("6", "₆"), ("7", "₇"), ("8", "₈"),
    ("9", "₉"), ("+", "₊"), ("-", "₋"), ("−", "₋"), ("=", "₌"), ("(", "₍"), (")", "₎"), ("a", "ₐ"), ("e", "ₑ"),
    ("h", "ₕ"), ("i", "ᵢ"), ("j", "ⱼ"), ("k", "ₖ"), ("l", "ₗ"), ("m", "ₘ"), ("n", "ₙ"), ("o", "ₒ"), ("p", "ₚ"),
    ("r", "ᵣ"), ("s", "ₛ"), ("t", "ₜ"), ("u", "ᵤ"), ("v", "ᵥ"), ("x", "ₓ"),
];

const DOUBLE_STRUCK: &[(&str, &str)] =
    &[("C", "ℂ"), ("H", "ℍ"), ("N", "ℕ"), ("P", "ℙ"), ("Q", "ℚ"), ("R", "ℝ"), ("Z", "ℤ")];

const SYMBOLS: &[(&str, &str)] = &[
    ("alpha", "α"), ("beta", "β"), ("gamma", "γ"), ("delta", "δ"), ("epsilon", "ϵ"), ("varepsilon", "ε"),
    ("zeta", "ζ"), ("eta", "η"), ("theta", "θ"), ("vartheta", "ϑ"), ("iota", "ι"), ("kappa", "κ"), ("lambda", "λ"),
    ("mu", "μ"), ("nu", "ν"), ("xi", "ξ"), ("pi", "π"), ("varpi", "ϖ"), ("rho", "ρ"), ("sigma", "σ"), ("tau", "τ"),
    ("upsilon", "υ"), ("phi", "ϕ"), ("varphi", "φ"), ("chi", "χ"), ("psi", "ψ"), ("omega", "ω"), ("Gamma", "Γ"),
    ("Delta", "Δ"), ("Theta", "Θ"), ("Lambda", "Λ"), ("Xi", "Ξ"), ("Pi", "Π"), ("Sigma", "Σ"), ("Upsilon", "Υ"),
    ("Phi", "Φ"), ("Psi", "Ψ"), ("Omega", "Ω"), ("times", "×"), ("cdot", "·"), ("div", "÷"), ("pm", "±"),
    ("mp", "∓"), ("le", "≤"), ("leq", "≤"), ("ge", "≥"), ("geq", "≥"), ("ne", "≠"), ("neq", "≠"), ("approx", "≈"),
    ("equiv", "≡"), ("sim", "∼"), ("simeq", "≃"), ("cong", "≅"), ("propto", "∝"), ("infty", "∞"), ("sum", "∑"),
    ("prod", "∏"), ("int", "∫"), ("iint", "∬"), ("oint", "∮"), ("partial", "∂"), ("nabla", "∇"), ("to", "→"),
    ("rightarrow", "→"), ("leftarrow", "←"), ("gets", "←"), ("leftrightarrow", "↔"), ("Rightarrow", "⇒"),
    ("Leftarrow", "⇐"), ("Leftrightarrow", "⇔"), ("iff", "⇔"), ("implies", "⟹"), ("mapsto", "↦"), ("in", "∈"),
    ("notin", "∉"), ("ni", "∋"), ("subset", "⊂"), ("subseteq", "⊆"), ("supset", "⊃"), ("supseteq", "⊇"),
    ("cup", "∪"), ("cap", "∩"), ("setminus", "∖"), ("emptyset", "∅"), ("varnothing", "∅"), ("forall", "∀"),
    ("exists", "∃"), ("neg", "¬"), ("lnot", "¬"), ("land", "∧"), ("wedge", "∧"), ("lor", "∨"), ("vee", "∨"),
    ("oplus", "⊕"), ("otimes", "⊗"), ("ldots", "…"), ("dots", "…"), ("cdots", "⋯"), ("vdots", "⋮"), ("circ", "∘"),
    ("degree", "°"), ("angle", "∠"), ("perp", "⊥"), ("parallel", "∥"), ("mid", "∣"), ("langle", "⟨"),
    ("rangle", "⟩"), ("lfloor", "⌊"), ("rfloor", "⌋"), ("lceil", "⌈"), ("rceil", "⌉"), ("hbar", "ℏ"), ("ell", "ℓ"),
    ("Re", "ℜ"), ("Im", "ℑ"), ("aleph", "ℵ"), ("prime", "′"), ("star", "⋆"), ("ast", "∗"), ("bullet", "•"),
    ("checkmark", "✓"), ("left", ""), ("right", ""), ("big", ""), ("Big", ""), ("bigg", ""), ("Bigg", ""),
    ("displaystyle", ""), ("textstyle", ""), ("limits", ""), ("nolimits", ""), ("quad", " "), ("qquad", " "),
];

