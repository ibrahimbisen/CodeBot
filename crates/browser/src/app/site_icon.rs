use super::{AppTab, BrowserApp, lock};
use crate::tab::Tab;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::Mutex;
use std::time::Duration;
use url::Url;

const SCRIPT: &str = include_str!("site_icon_script.js");
const WAIT: Duration = Duration::from_secs(10);
const MAX_BYTES: usize = 512 * 1024;
const MAX_SVG_BYTES: usize = 16 * 1024;
const MAX_ADDRESS: usize = MAX_BYTES * 2;
const MAX_SIDE: u32 = 2_048;
const SIDE: u32 = 48;
const REMEMBERED: usize = 100;

pub(super) struct SiteIcon {
    origin: String,
    data: Option<String>,
}

#[derive(Default)]
pub(super) struct SiteIcons(Mutex<VecDeque<(String, Option<String>)>>);

impl SiteIcons {
    fn known(&self, address: &str) -> Option<Option<String>> {
        lock(&self.0).iter().find(|(known, _)| known == address).map(|(_, icon)| icon.clone())
    }

    fn remember(&self, address: &str, icon: Option<String>) {
        let mut icons = lock(&self.0);
        icons.retain(|(known, _)| known != address);
        icons.push_back((address.to_string(), icon));
        if icons.len() > REMEMBERED {
            icons.pop_front();
        }
    }
}

fn web_origin(address: &str) -> Option<String> {
    let url = Url::parse(address).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.origin().ascii_serialization())
}

pub(super) fn shown_icon<'a>(tab: &'a AppTab, address: &str) -> Option<&'a str> {
    let icon = tab.site_icon.as_ref()?;
    (web_origin(address).as_ref() == Some(&icon.origin)).then_some(icon.data.as_deref()).flatten()
}

fn is_svg(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1_024)]);
    let head = head.trim_start_matches('\u{feff}').trim_start();
    head.starts_with('<') && head.contains("<svg")
}

fn small_picture(bytes: &[u8]) -> Option<String> {
    if is_svg(bytes) {
        return (bytes.len() <= MAX_SVG_BYTES).then(|| format!("data:image/svg+xml;base64,{}", STANDARD.encode(bytes)));
    }
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let mut picture = reader.decode().ok()?;
    if picture.width() > SIDE || picture.height() > SIDE {
        picture = picture.resize(SIDE, SIDE, FilterType::Triangle);
    }
    let picture = picture.to_rgba8();
    if picture.pixels().all(|pixel| pixel.0[3] == 0) {
        return None;
    }
    let mut png = Vec::new();
    DynamicImage::ImageRgba8(picture).write_to(&mut Cursor::new(&mut png), ImageFormat::Png).ok()?;
    Some(format!("data:image/png;base64,{}", STANDARD.encode(png)))
}

fn data_address_bytes(address: &str) -> Option<Vec<u8>> {
    let (kind, data) = address.strip_prefix("data:")?.split_once(',')?;
    let data: Vec<u8> = percent_decoded(data);
    if kind.to_ascii_lowercase().ends_with(";base64") {
        let text: Vec<u8> = data.into_iter().filter(|byte| !byte.is_ascii_whitespace()).collect();
        return STANDARD.decode(text).ok();
    }
    Some(data)
}

fn percent_decoded(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        decoded.push(escaped.unwrap_or(bytes[index]));
        index += if escaped.is_some() { 3 } else { 1 };
    }
    decoded
}

async fn downloaded(page: &Tab, address: &str) -> Option<Vec<u8>> {
    let session = Some(page.session());
    let options = json!({ "disableCache": false, "includeCredentials": true });
    let request = json!({ "frameId": page.target_id(), "url": address, "options": options });
    let answer = page.cdp().send("Network.loadNetworkResource", request, session).await.ok()?;
    let handle = answer["resource"]["stream"].as_str()?.to_string();
    let mut bytes = Vec::new();
    let mut complete = false;
    while answer["resource"]["success"] == json!(true) && bytes.len() <= MAX_BYTES {
        let Ok(part) = page.cdp().send("IO.read", json!({ "handle": handle, "size": 65_536 }), session).await else { break };
        let text = part["data"].as_str().unwrap_or_default();
        match part["base64Encoded"].as_bool() {
            Some(true) => bytes.extend(STANDARD.decode(text).unwrap_or_default()),
            _ => bytes.extend(text.as_bytes()),
        }
        if part["eof"] == json!(true) {
            complete = true;
            break;
        }
    }
    let _ = page.cdp().send("IO.close", json!({ "handle": handle }), session).await;
    (complete && bytes.len() <= MAX_BYTES).then_some(bytes)
}

impl BrowserApp {
    pub(super) fn read_site_icon(&self, tab_id: &str) {
        let me = self.me.clone();
        let tab_id = tab_id.to_string();
        self.rt.spawn(async move {
            if let Some(app) = me.upgrade() {
                let _ = tokio::time::timeout(WAIT, app.find_site_icon(&tab_id)).await;
            }
        });
    }

    async fn find_site_icon(&self, tab_id: &str) -> Option<()> {
        let host_id = lock(&self.state).tab(tab_id)?.host_id.clone()?;
        let page = self.hosts.of_tab(&host_id).tab_raw(&host_id).await.ok()?;
        let found = page.automation_call(SCRIPT, vec![]).await.ok()?;
        let origin = web_origin(found["page"].as_str()?)?;
        let mut data = None;
        for address in found["icons"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            data = self.site_icon_at(&page, address).await;
            if data.is_some() {
                break;
            }
        }
        let changed = {
            let mut state = lock(&self.state);
            let tab = state.tab_mut(tab_id)?;
            let changed = !tab.site_icon.as_ref().is_some_and(|icon| icon.origin == origin && icon.data == data);
            tab.site_icon = Some(SiteIcon { origin, data });
            changed
        };
        if changed {
            self.emit_changed();
        }
        Some(())
    }

    async fn site_icon_at(&self, page: &Tab, address: &str) -> Option<String> {
        if address.len() > MAX_ADDRESS {
            return None;
        }
        if let Some(known) = self.site_icons.known(address) {
            return known;
        }
        let bytes = match address.starts_with("data:") {
            true => data_address_bytes(address),
            false if web_origin(address).is_some() => downloaded(page, address).await,
            false => None,
        };
        let icon = match bytes {
            Some(bytes) => tokio::task::spawn_blocking(move || small_picture(&bytes)).await.ok().flatten(),
            None => None,
        };
        self.site_icons.remember(address, icon.clone());
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(side: u32, format: ImageFormat, alpha: u8) -> Vec<u8> {
        let pixels = image::RgbaImage::from_pixel(side, side, image::Rgba([200, 30, 30, alpha]));
        let mut bytes = Vec::new();
        DynamicImage::ImageRgba8(pixels).write_to(&mut Cursor::new(&mut bytes), format).unwrap();
        bytes
    }

    fn side_of(icon: &str) -> u32 {
        let png = STANDARD.decode(icon.strip_prefix("data:image/png;base64,").unwrap()).unwrap();
        image::load_from_memory(&png).unwrap().width()
    }

    #[test]
    fn makes_a_small_picture_of_each_kind_of_icon() {
        assert_eq!(side_of(&small_picture(&picture(200, ImageFormat::Png, 255)).unwrap()), SIDE);
        assert_eq!(side_of(&small_picture(&picture(16, ImageFormat::Png, 255)).unwrap()), 16);
        assert_eq!(side_of(&small_picture(&picture(64, ImageFormat::Ico, 255)).unwrap()), SIDE);
        let svg = br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"/>"#;
        assert!(small_picture(svg).unwrap().starts_with("data:image/svg+xml;base64,"));
    }

    #[test]
    fn leaves_out_what_is_no_icon() {
        assert_eq!(small_picture(b"<!doctype html><title>Not found</title>"), None);
        assert_eq!(small_picture(b""), None);
        assert_eq!(small_picture(&picture(16, ImageFormat::Png, 0)), None, "a picture that nobody can see");
        assert_eq!(small_picture(format!("<svg>{}</svg>", " ".repeat(MAX_SVG_BYTES)).as_bytes()), None);
    }

    #[test]
    fn reads_icons_that_stand_in_the_page() {
        assert_eq!(data_address_bytes("data:image/svg+xml,%3Csvg%20id='a'/%3E").unwrap(), b"<svg id='a'/>");
        assert_eq!(data_address_bytes("data:image/png;base64,QUJD").unwrap(), b"ABC");
        assert_eq!(data_address_bytes("data:,").unwrap(), b"");
        assert_eq!(data_address_bytes("https://a.test/x.png"), None);
    }

    #[test]
    fn remembers_a_limited_number_of_icons() {
        let icons = SiteIcons::default();
        icons.remember("https://a.test/icon.png", None);
        assert_eq!(icons.known("https://a.test/icon.png"), Some(None));
        for index in 0..REMEMBERED {
            icons.remember(&format!("https://b.test/{index}.png"), Some("data:".into()));
        }
        assert_eq!(icons.known("https://a.test/icon.png"), None);
        assert_eq!(icons.known("https://b.test/0.png"), Some(Some("data:".into())));
    }
}
