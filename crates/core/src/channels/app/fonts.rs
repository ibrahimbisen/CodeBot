//! `app:list-installed-fonts`: `listInstalledFonts` of `src/main/installed-fonts.ts`. The system lists the font
//! families (`NSFontManager` through `osascript` on macOS, `InstalledFontCollection` through PowerShell on Windows,
//! `fc-list` elsewhere); a failed listing is an empty list. Windows leaves out the symbol fonts, listed once.
use std::collections::BTreeSet;
use std::io::Read as _;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// `LIST_TIMEOUT_MS`, `LIST_MAX_BUFFER`.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_MAX_BUFFER: usize = 8 * 1024 * 1024;

fn power_shell(script: &str) -> (String, Vec<String>) {
    let script = format!("[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; {script}");
    ("powershell.exe".to_owned(), ["-NoProfile", "-NonInteractive", "-Command", &script].map(str::to_owned).to_vec())
}

/// `fontListCommand(process.platform)`.
fn font_list_command() -> (String, Vec<String>) {
    if cfg!(target_os = "macos") {
        let script = r#"ObjC.import("AppKit"); ObjC.deepUnwrap($.NSFontManager.sharedFontManager.availableFontFamilies).join("\n")"#;
        ("/usr/bin/osascript".to_owned(), ["-l", "JavaScript", "-e", script].map(str::to_owned).to_vec())
    } else if cfg!(windows) {
        power_shell(
            "Add-Type -AssemblyName System.Drawing; (New-Object System.Drawing.Text.InstalledFontCollection).Families | ForEach-Object { $_.Name }",
        )
    } else {
        ("fc-list".to_owned(), vec!["--format".to_owned(), "%{family[0]}\\n".to_owned()])
    }
}

/// `WINDOWS_SYMBOL_FONTS_COMMAND`.
fn symbol_fonts_command() -> (String, Vec<String>) {
    power_shell(
        &[
            "Add-Type -AssemblyName PresentationCore",
            "$families = @([System.Windows.Media.Fonts]::SystemFontFamilies)",
            "try { $families += @([System.Windows.Media.Fonts]::GetFontFamilies((Join-Path $env:LOCALAPPDATA 'Microsoft\\Windows\\Fonts\\'))) } catch {}",
            "foreach ($family in $families) { try { foreach ($typeface in $family.GetTypefaces()) { $glyphs = $null; if ($typeface.TryGetGlyphTypeface([ref]$glyphs) -and $glyphs.Symbol) { $glyphs.Win32FamilyNames.Values } } } catch {} }",
            "exit 0",
        ]
        .join("; "),
    )
}

/// `execFile(command, args, { timeout, maxBuffer, windowsHide })`: the standard output, or the failure.
pub fn run((command, args): (String, Vec<String>)) -> Result<String, String> {
    let mut child = codebot_bridge::process::hide_console(&mut Command::new(&command))
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("{command}: {error}"))?;
    let mut stdout = child.stdout.take().ok_or("no output")?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = (&mut stdout).take(LIST_MAX_BUFFER as u64 + 1).read_to_end(&mut bytes);
        read.map(|_| bytes)
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            break status;
        }
        if started.elapsed() > LIST_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{command} timed out"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let bytes = reader.join().map_err(|_| "the output reader stopped".to_owned())?.map_err(|error| error.to_string())?;
    if bytes.len() > LIST_MAX_BUFFER {
        return Err("maxBuffer exceeded".to_owned());
    }
    if !status.success() {
        return Err(format!("{command} ended with {status}"));
    }
    String::from_utf8(bytes).map_err(|error| error.to_string())
}

/// `isAppFontFamily`: trimmed, 1 to 128 characters, no control character, `"`, `\`, `;`, `{`, `}`, `<` or `>`.
pub fn is_app_font_family(family: &str) -> bool {
    let count = family.chars().count();
    family.trim_matches(crate::app_prefs::js_space) == family
        && (1..=128).contains(&count)
        && !family.chars().any(|c| c.is_control() || matches!(c, '"' | '\\' | ';' | '{' | '}' | '<' | '>'))
}

/// `parseFontFamilies`: one family per line, trimmed, without hidden (`.`) and unusable names, once each, in
/// `localeCompare` order.
pub fn parse_font_families(output: &str) -> Vec<String> {
    let mut families: Vec<String> = output
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).trim_matches(crate::app_prefs::js_space))
        .filter(|family| !family.starts_with('.') && is_app_font_family(family))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let collator = icu_collator::Collator::try_new(Default::default(), Default::default()).ok();
    families.sort_by(|left, right| match &collator {
        Some(collator) => collator.compare(left, right),
        None => left.to_lowercase().cmp(&right.to_lowercase()),
    });
    families
}

/// `symbolFontsCache`: listed once per process (a failed listing is cached as none, as Electron caches the empty
/// set).
fn symbol_fonts() -> &'static BTreeSet<String> {
    static CACHE: OnceLock<BTreeSet<String>> = OnceLock::new();
    CACHE.get_or_init(|| match run(symbol_fonts_command()) {
        Ok(output) => parse_font_families(&output).into_iter().collect(),
        Err(error) => {
            tracing::warn!(target: "installed-fonts", %error, "The list of symbol fonts did not load.");
            BTreeSet::new()
        }
    })
}

/// `listInstalledFonts()`.
pub async fn list() -> Vec<String> {
    tokio::task::spawn_blocking(|| {
        let listed = run(font_list_command());
        let symbols = if cfg!(windows) { Some(symbol_fonts()) } else { None };
        match listed {
            Ok(output) => parse_font_families(&output)
                .into_iter()
                .filter(|family| symbols.is_none_or(|symbols| !symbols.contains(family)))
                .collect(),
            Err(error) => {
                tracing::warn!(target: "installed-fonts", %error, "The list of installed fonts did not load.");
                Vec::new()
            }
        }
    })
    .await
    .unwrap_or_default()
}

/// `process.getSystemVersion()`: the macOS product version (`sw_vers`), else the kernel release; `None` on Windows.
pub fn system_version() -> Option<String> {
    let command = if cfg!(target_os = "macos") {
        ("/usr/bin/sw_vers".to_owned(), vec!["-productVersion".to_owned()])
    } else if cfg!(windows) {
        return None;
    } else {
        ("uname".to_owned(), vec!["-r".to_owned()])
    };
    run(command).ok().map(|text| text.trim().to_owned()).filter(|text| !text.is_empty())
}
