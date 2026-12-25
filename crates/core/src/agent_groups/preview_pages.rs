//! The file preview pages (`src/main/file-preview-pages.ts`): HTML and PDF previews kept in memory and served at
//! `codebot-visual://preview/<uuid>`. One store per app ([`preview_pages`] of the `agentAttachments` channels); the
//! shell's `codebot-visual` protocol (`features/protocols.rs`) reads a page with [`FilePreviewPages::page`] and an image
//! or style sheet next to a local HTML preview with [`FilePreviewPages::read_asset`], then builds the response as
//! `FilePreviewPages.response` does (`pdfResponse`, `chatVisualResponse` with the `<base>` of [`PreviewPage::base`],
//! `fileResponse` with `attachmentDocumentHeaders`).
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// `FILE_PREVIEW_PAGE_CAPACITY`.
const CAPACITY: usize = 8;
/// `ATTACHMENT_LIMITS.fileBytes`.
pub const FILE_BYTES: usize = 100 * 1024 * 1024;
/// `CHAT_VISUAL_PAGE_LIMIT`.
pub const CHAT_VISUAL_PAGE_LIMIT: usize = 8 * 1024 * 1024;
const PREFIX: &str = "codebot-visual://preview/";

/// `PAGE_ASSET_TYPES`.
const ASSET_TYPES: &[(&str, &str)] = &[
    ("avif", "image/avif"),
    ("css", "text/css; charset=utf-8"),
    ("gif", "image/gif"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("png", "image/png"),
    ("svg", "image/svg+xml"),
    ("webp", "image/webp"),
];

/// One page: its bytes, whether it is a PDF, and the folder of a local HTML file (for its images and styles).
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewPage {
    pub bytes: Vec<u8>,
    pub pdf: bool,
    pub folder: Option<PathBuf>,
}

impl PreviewPage {
    /// The `<base href>` that `response` adds to the head of a local HTML page (none when the page has its own).
    pub fn base(&self, address: &str) -> Option<String> {
        self.folder.as_ref()?;
        let html = String::from_utf8_lossy(&self.bytes).to_lowercase();
        let own_base = html.match_indices("<base").any(|(at, _)| {
            let tag = &html[at..];
            let end = tag.find('>').unwrap_or(tag.len());
            tag.as_bytes().get(5).is_some_and(|c| !c.is_ascii_alphanumeric()) && has_href(&tag[5..end])
        });
        (!own_base).then(|| format!("<base href=\"{address}/\">"))
    }
}

/// `\bhref\s*=` inside a tag.
fn has_href(attributes: &str) -> bool {
    attributes.match_indices("href").any(|(at, _)| {
        let before = attributes[..at].chars().last();
        let word_start = before.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        word_start && attributes[at + 4..].trim_start().starts_with('=')
    })
}

/// `isPdfMimeType`.
fn is_pdf(mime_type: &str) -> bool {
    mime_type.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("application/pdf")
}

/// `isChatVisualMimeType`.
pub fn is_chat_visual_mime_type(mime_type: &str) -> bool {
    mime_type.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case("text/html")
}

/// `pageByteLimit`: PDFs up to the file limit, HTML up to the page limit, nothing else.
fn page_limit(mime_type: &str) -> Option<usize> {
    if is_pdf(mime_type) {
        Some(FILE_BYTES)
    } else if is_chat_visual_mime_type(mime_type) {
        Some(CHAT_VISUAL_PAGE_LIMIT)
    } else {
        None
    }
}

/// `isFilePreviewPageUrl`: `codebot-visual://preview/` and a lowercase UUID.
pub fn is_preview_page_url(value: &str) -> bool {
    let Some(id) = value.strip_prefix(PREFIX) else { return false };
    let groups: Vec<&str> = id.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, length)| {
            group.len() == length && group.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
}

/// `pageAssetType(path)`: the type of an image or style sheet path with plain segments.
fn asset_type(path: &str) -> Option<&'static str> {
    if path.contains(['\0', '\\', ':']) || path.split('/').any(|segment| segment.is_empty() || segment.starts_with('.')) {
        return None;
    }
    let name = path.rsplit('/').next().unwrap_or_default();
    let extension = match name.rfind('.') {
        Some(dot) if dot > 0 => name[dot + 1..].to_lowercase(),
        _ => return None,
    };
    ASSET_TYPES.iter().find(|(known, _)| *known == extension).map(|(_, kind)| *kind)
}

/// `decodeURIComponent`: `None` for a bad escape or bytes that are not UTF-8.
fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = text.get(at + 1..at + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[derive(Default)]
struct State {
    pages: HashMap<String, PreviewPage>,
    generation: u64,
}

/// `FilePreviewPages`.
#[derive(Default)]
pub struct FilePreviewPages {
    state: Mutex<State>,
}

impl FilePreviewPages {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `generation`: a preview started before [`clear`](Self::clear) adds no page.
    pub fn generation(&self) -> u64 {
        self.state().generation
    }

    /// `clear()` (the main window reloads).
    pub fn clear(&self) {
        let mut state = self.state();
        state.generation += 1;
        state.pages.clear();
    }

    /// `add(mimeType, bytes, generation, folder?)`: the page address, or `None` (old generation, too large, not a
    /// page type, or the store is full).
    pub fn add(&self, mime_type: &str, bytes: &[u8], generation: u64, folder: Option<PathBuf>) -> Option<String> {
        let mut state = self.state();
        let fits = page_limit(mime_type).is_some_and(|limit| bytes.len() <= limit);
        if generation != state.generation || !fits || state.pages.len() >= CAPACITY {
            return None;
        }
        let address = format!("{PREFIX}{}", uuid::Uuid::new_v4());
        state.pages.insert(address.clone(), PreviewPage { bytes: bytes.to_vec(), pdf: is_pdf(mime_type), folder });
        Some(address)
    }

    /// `release(address)`.
    pub fn release(&self, address: &str) {
        self.state().pages.remove(address);
    }

    /// `#page(url)`: the page of a `GET` of `url` (no user, password or query).
    pub fn page(&self, url: &url::Url) -> Option<PreviewPage> {
        if !url.username().is_empty() || url.password().is_some() || url.query().is_some() {
            return None;
        }
        let address = format!("{}://{}{}", url.scheme(), url.host_str().unwrap_or_default(), url.path());
        if !is_preview_page_url(&address) {
            return None;
        }
        self.state().pages.get(&address).cloned()
    }

    /// `#asset(url)`: the file (resolved, inside the page's folder) and its content type of an image or style sheet
    /// that a local HTML page asks for (`codebot-visual://preview/<uuid>/<path>`).
    pub fn asset(&self, url: &url::Url) -> Option<(PathBuf, &'static str)> {
        if !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        let rest = url.path().strip_prefix('/')?;
        let (id, path) = rest.split_once('/')?;
        if id.is_empty() || path.is_empty() {
            return None;
        }
        let page = format!("{}://{}/{id}", url.scheme(), url.host_str().unwrap_or_default());
        let folder = self.state().pages.get(&page)?.folder.clone()?;
        let path = decode_uri_component(path)?;
        asset_type(&path)?;
        let file = std::fs::canonicalize(path.split('/').fold(folder.clone(), |joined, part| joined.join(part))).ok()?;
        let inside = file.strip_prefix(&folder).ok()?;
        let relative: Vec<String> = inside.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
        if relative.is_empty() {
            return None;
        }
        asset_type(&relative.join("/")).map(|kind| (file, kind))
    }
}

impl FilePreviewPages {
    /// [`asset`](Self::asset) read as the attachments read files (a regular file only, opened without waiting, at
    /// most the file limit): what the shell's protocol should serve, so a FIFO or device next to a page cannot block it.
    pub fn read_asset(&self, url: &url::Url) -> Option<(Vec<u8>, &'static str)> {
        let (path, kind) = self.asset(url)?;
        super::attachments::read_bounded(&path, FILE_BYTES, "error.attachment.fileTooLarge").ok().map(|bytes| (bytes, kind))
    }
}

/// The folder of a local HTML preview (`realpath(dirname(path))`), `None` when it cannot be read.
pub fn page_folder(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path.parent()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> url::Url {
        url::Url::parse(text).unwrap()
    }

    #[test]
    fn pages_are_html_or_pdf_within_their_limits_and_the_capacity() {
        let pages = FilePreviewPages::default();
        assert!(pages.add("image/png", b"x", 0, None).is_none());
        assert!(pages.add("text/html", &vec![0; CHAT_VISUAL_PAGE_LIMIT + 1], 0, None).is_none());
        let first = pages.add("Application/PDF; x", b"%PDF", 0, None).unwrap();
        assert!(is_preview_page_url(&first));
        assert!(pages.page(&url(&first)).unwrap().pdf);
        assert!(pages.page(&url(&format!("{first}?a=1"))).is_none());
        for _ in 1..CAPACITY {
            assert!(pages.add("text/html", b"<p>", 0, None).is_some());
        }
        assert!(pages.add("text/html", b"<p>", 0, None).is_none());
        pages.release(&first);
        assert!(pages.page(&url(&first)).is_none());
        let generation = pages.generation();
        pages.clear();
        assert!(pages.add("text/html", b"<p>", generation, None).is_none());
        assert!(pages.add("text/html", b"<p>", pages.generation(), None).is_some());
    }

    #[test]
    fn a_local_page_gets_a_base_and_its_assets_stay_in_its_folder() {
        let folder = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(folder.path()).unwrap();
        std::fs::write(root.join("a.png"), b"png").unwrap();
        std::fs::write(root.join("notes.txt"), b"t").unwrap();
        let pages = FilePreviewPages::default();
        let address = pages.add("text/html", b"<img src=a.png>", 0, Some(root.clone())).unwrap();
        let page = pages.page(&url(&address)).unwrap();
        assert_eq!(page.base(&address), Some(format!("<base href=\"{address}/\">")));
        let own = PreviewPage { bytes: b"<BASE HREF='x'>".to_vec(), pdf: false, folder: Some(root.clone()) };
        assert_eq!(own.base(&address), None);
        assert_eq!(pages.asset(&url(&format!("{address}/a.png"))), Some((root.join("a.png"), "image/png")));
        assert_eq!(pages.read_asset(&url(&format!("{address}/a.png"))), Some((b"png".to_vec(), "image/png")));
        assert!(pages.asset(&url(&format!("{address}/notes.txt"))).is_none());
        assert!(pages.asset(&url(&format!("{address}/.hidden.png"))).is_none());
        assert!(pages.asset(&url(&format!("{address}/missing.png"))).is_none());
    }
}
