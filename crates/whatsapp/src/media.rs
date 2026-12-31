//! Media of messages: the keys (`getMediaKeys`), encrypting for upload (`encryptedStream`), the upload to a
//! media host (`getWAUploadToServer`), downloading and decrypting (`downloadContentFromMessage`) and the
//! re-upload request for old media (`encryptMediaRetryRequest`, `decodeMediaRetryNode`).
//!
//! Files are held in memory: CodeBot sends at most 64 MB and the download has a byte limit.
//! Unlike Baileys, a download checks the 10-byte HMAC at the end of the file (WhatsApp Web does too).
use crate::binary::jid::jid_normalized_user;
use crate::binary::Node;
use crate::crypto::{
    aes_cbc_decrypt, aes_cbc_encrypt, aes_gcm_decrypt, aes_gcm_encrypt, hkdf, hmac_sha256_parts, random_bytes,
    sha256,
};
use crate::proto;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD};
use base64::Engine;
use prost::Message as _;
use std::time::Duration;

pub const DEF_MEDIA_HOST: &str = "mmg.whatsapp.net";
pub const DEFAULT_ORIGIN: &str = "https://web.whatsapp.com";
const MAC_LENGTH: usize = 10;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_REDIRECTS: u32 = 5;
const MEDIA_DOMAINS: [&str; 2] = ["whatsapp.net", "fbcdn.net"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaType {
    Image,
    Video,
    Audio,
    Document,
    Sticker,
}

impl MediaType {
    /// `MEDIA_HKDF_KEY_MAPPING`.
    pub fn hkdf_info(self) -> &'static str {
        match self {
            MediaType::Image | MediaType::Sticker => "WhatsApp Image Keys",
            MediaType::Video => "WhatsApp Video Keys",
            MediaType::Audio => "WhatsApp Audio Keys",
            MediaType::Document => "WhatsApp Document Keys",
        }
    }

    /// `MEDIA_PATH_MAP`.
    pub fn upload_path(self) -> &'static str {
        match self {
            MediaType::Image | MediaType::Sticker => "/mms/image",
            MediaType::Video => "/mms/video",
            MediaType::Audio => "/mms/audio",
            MediaType::Document => "/mms/document",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("media key is missing or not 32 bytes")]
    Key,
    #[error("media file is damaged (HMAC mismatch)")]
    Mac,
    #[error("media file is too short")]
    Short,
    #[error("file_too_large")]
    TooLarge,
    #[error("media download failed with HTTP {0}")]
    Http(u16),
    #[error("{0}")]
    Other(String),
}

impl MediaError {
    fn other(error: impl std::fmt::Display) -> Self {
        MediaError::Other(error.to_string())
    }

    /// Old media the phone has to upload again (`404` and `410` in Baileys' `downloadMediaMessage`).
    pub fn is_gone(&self) -> bool {
        matches!(self, MediaError::Http(404) | MediaError::Http(410))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaKeys {
    pub iv: [u8; 16],
    pub cipher_key: [u8; 32],
    pub mac_key: [u8; 32],
}

/// `getMediaKeys`: HKDF of the media key to 112 bytes.
pub fn media_keys(media_key: &[u8], kind: MediaType) -> Result<MediaKeys, MediaError> {
    if media_key.is_empty() {
        return Err(MediaError::Key);
    }
    let expanded = hkdf(media_key, 112, None, kind.hkdf_info().as_bytes());
    Ok(MediaKeys {
        iv: expanded[..16].try_into().expect("16"),
        cipher_key: expanded[16..48].try_into().expect("32"),
        mac_key: expanded[48..80].try_into().expect("32"),
    })
}

#[derive(Debug, Clone)]
pub struct EncryptedMedia {
    pub media_key: [u8; 32],
    /// The ciphertext and the 10-byte MAC, as uploaded.
    pub data: Vec<u8>,
    pub file_sha256: [u8; 32],
    pub file_enc_sha256: [u8; 32],
    pub file_length: u64,
}

/// `encryptedStream` with a given media key (the tests pin it; `encrypt_media` makes a random one).
pub fn encrypt_media_with_key(plain: &[u8], kind: MediaType, media_key: [u8; 32]) -> Result<EncryptedMedia, MediaError> {
    let keys = media_keys(&media_key, kind)?;
    let mut data = aes_cbc_encrypt(&keys.cipher_key, &keys.iv, plain).map_err(MediaError::other)?;
    let mac = hmac_sha256_parts(&keys.mac_key, &[&keys.iv, &data]);
    data.extend_from_slice(&mac[..MAC_LENGTH]);
    Ok(EncryptedMedia {
        media_key,
        file_sha256: sha256(plain),
        file_enc_sha256: sha256(&data),
        file_length: plain.len() as u64,
        data,
    })
}

pub fn encrypt_media(plain: &[u8], kind: MediaType) -> Result<EncryptedMedia, MediaError> {
    encrypt_media_with_key(plain, kind, random_bytes::<32>())
}

/// Decrypts a downloaded file (ciphertext and MAC) and checks the MAC.
pub fn decrypt_media(data: &[u8], keys: &MediaKeys) -> Result<Vec<u8>, MediaError> {
    if data.len() < MAC_LENGTH + 16 {
        return Err(MediaError::Short);
    }
    let (ciphertext, mac) = data.split_at(data.len() - MAC_LENGTH);
    let expected = hmac_sha256_parts(&keys.mac_key, &[&keys.iv, ciphertext]);
    if !bool::from(subtle::ConstantTimeEq::ct_eq(&expected[..MAC_LENGTH], mac)) {
        return Err(MediaError::Mac);
    }
    aes_cbc_decrypt(&keys.cipher_key, &keys.iv, ciphertext).map_err(MediaError::other)
}

/// `encodeBase64EncodedStringForUpload`.
pub fn upload_token(file_enc_sha256: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(file_enc_sha256)
}

fn is_media_url(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.host_str().is_some_and(|host| {
            MEDIA_DOMAINS
                .iter()
                .any(|domain| host.strip_suffix(domain).is_some_and(|rest| rest.is_empty() || rest.ends_with('.')))
        })
}

pub fn download_url(direct_path: Option<&str>, url: Option<&str>) -> Option<String> {
    let media_url = url.and_then(|u| url::Url::parse(u).ok()).filter(is_media_url);
    match direct_path.filter(|p| !p.is_empty()) {
        Some(path) => {
            let host = media_url.as_ref().and_then(|u| u.host_str()).unwrap_or(DEF_MEDIA_HOST);
            path.starts_with('/').then(|| format!("https://{host}{path}"))
        }
        None => media_url.map(String::from),
    }
}

/// The media connection (`refreshMediaConn`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaConn {
    pub auth: String,
    pub ttl_seconds: u64,
    pub hosts: Vec<String>,
}

pub fn media_conn_query() -> Node {
    Node::new("iq")
        .attr("type", "set")
        .attr("xmlns", "w:m")
        .attr("to", crate::binary::jid::S_WHATSAPP_NET)
        .children(vec![Node::new("media_conn")])
}

pub fn parse_media_conn(result: &Node) -> Result<MediaConn, MediaError> {
    let conn = result.child("media_conn").ok_or_else(|| MediaError::other("no media_conn"))?;
    Ok(MediaConn {
        auth: conn.get_attr("auth").unwrap_or_default().to_string(),
        ttl_seconds: conn.get_attr("ttl").and_then(|t| t.parse().ok()).unwrap_or(0),
        hosts: conn
            .children_by_tag("host")
            .filter_map(|h| h.get_attr("hostname").map(str::to_string))
            .collect(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uploaded {
    pub url: String,
    pub direct_path: String,
}

/// Where uploads and downloads go. `https` for WhatsApp; the tests point it at a local `http` server.
#[derive(Debug, Clone)]
pub struct MediaHttp {
    pub scheme: &'static str,
}

impl Default for MediaHttp {
    fn default() -> Self {
        MediaHttp { scheme: "https" }
    }
}

impl MediaHttp {
    fn agent(&self, timeout: Duration, max_redirects: u32) -> ureq::Agent {
        ureq::Agent::config_builder()
            .tls_config(codebot_tls::for_ureq())
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(max_redirects)
            .build()
            .into()
    }

    /// `getWAUploadToServer`: tries each host in turn. Blocking; call from `spawn_blocking`.
    pub fn upload(&self, conn: &MediaConn, kind: MediaType, media: &EncryptedMedia) -> Result<Uploaded, MediaError> {
        let token = upload_token(&media.file_enc_sha256);
        let agent = self.agent(UPLOAD_TIMEOUT, MAX_REDIRECTS);
        let mut last = String::from("no media hosts");
        for host in &conn.hosts {
            let url = format!(
                "{}://{host}{}/{token}?auth={}&token={token}",
                self.scheme,
                kind.upload_path(),
                url::form_urlencoded::byte_serialize(conn.auth.as_bytes()).collect::<String>(),
            );
            let response = agent
                .post(&url)
                .header("Content-Type", "application/octet-stream")
                .header("Origin", DEFAULT_ORIGIN)
                .send(&media.data[..]);
            match response {
                Ok(mut response) => {
                    let body: serde_json::Value = response
                        .body_mut()
                        .read_to_string()
                        .ok()
                        .and_then(|text| serde_json::from_str(&text).ok())
                        .unwrap_or(serde_json::Value::Null);
                    let url = body.get("url").and_then(|u| u.as_str());
                    let direct_path = body.get("direct_path").and_then(|u| u.as_str());
                    if url.is_some() || direct_path.is_some() {
                        return Ok(Uploaded {
                            url: url.unwrap_or_default().to_string(),
                            direct_path: direct_path.unwrap_or_default().to_string(),
                        });
                    }
                    last = format!("upload failed on {host} (HTTP {})", response.status().as_u16());
                }
                Err(error) => last = format!("upload failed on {host}: {error}"),
            }
            tracing::warn!("WhatsApp: {last}");
        }
        Err(MediaError::Other(format!("Media upload failed on all hosts ({last})")))
    }

    fn fetch(&self, first_url: String) -> Result<ureq::http::Response<ureq::Body>, MediaError> {
        let agent = self.agent(DOWNLOAD_TIMEOUT, 0);
        let mut url = url::Url::parse(&first_url).map_err(MediaError::other)?;
        for _ in 0..=MAX_REDIRECTS {
            if self.scheme == "https" && !is_media_url(&url) {
                return Err(MediaError::other("file_unavailable"));
            }
            let response = agent
                .get(url.as_str())
                .header("Origin", DEFAULT_ORIGIN)
                .call()
                .map_err(MediaError::other)?;
            let next = response
                .status()
                .is_redirection()
                .then(|| response.headers().get("location").and_then(|location| location.to_str().ok()))
                .flatten()
                .map(|location| url.join(location));
            match next {
                Some(next) => url = next.map_err(MediaError::other)?,
                None => return Ok(response),
            }
        }
        Err(MediaError::other("too many redirects"))
    }

    /// Downloads and decrypts. Blocking; call from `spawn_blocking`.
    pub fn download(&self, url: &str, keys: &MediaKeys, max_bytes: u64) -> Result<Vec<u8>, MediaError> {
        let url = if self.scheme != "https" {
            url.replacen("https://", &format!("{}://", self.scheme), 1)
        } else {
            url.to_string()
        };
        let mut response = self.fetch(url)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(MediaError::Http(status));
        }
        // The encrypted file is at most one block and the MAC longer than the plain file.
        let limit = max_bytes.saturating_add(16 + MAC_LENGTH as u64);
        let data = response
            .body_mut()
            .with_config()
            .limit(limit.saturating_add(1))
            .read_to_vec()
            .map_err(MediaError::other)?;
        if data.len() as u64 > limit {
            return Err(MediaError::TooLarge);
        }
        let plain = decrypt_media(&data, keys)?;
        if plain.len() as u64 > max_bytes {
            return Err(MediaError::TooLarge);
        }
        Ok(plain)
    }
}

/// The downloadable part of a received media message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloadable {
    pub kind: MediaType,
    pub media_key: Vec<u8>,
    pub direct_path: Option<String>,
    pub url: Option<String>,
    pub mimetype: Option<String>,
    pub file_name: Option<String>,
    pub file_length: Option<u64>,
}

/// The media of a message (`downloadMediaMessage` finds the first media field).
pub fn downloadable(message: &proto::Message) -> Option<Downloadable> {
    let message = crate::message::normalize_message_content(message);
    macro_rules! of {
        ($field:expr, $kind:expr, $name:expr) => {
            if let Some(m) = $field.as_ref() {
                return Some(Downloadable {
                    kind: $kind,
                    media_key: m.media_key.clone()?,
                    direct_path: m.direct_path.clone(),
                    url: m.url.clone(),
                    mimetype: m.mimetype.clone(),
                    file_name: $name(m),
                    file_length: m.file_length,
                });
            }
        };
    }
    of!(message.image_message, MediaType::Image, |_m: &proto::message::ImageMessage| None);
    of!(message.video_message, MediaType::Video, |_m: &proto::message::VideoMessage| None);
    of!(message.audio_message, MediaType::Audio, |_m: &proto::message::AudioMessage| None);
    of!(message.sticker_message, MediaType::Sticker, |_m: &proto::message::StickerMessage| None);
    of!(
        message.document_message,
        MediaType::Document,
        |m: &proto::message::DocumentMessage| m.file_name.clone()
    );
    if let Some(m) = message
        .document_with_caption_message
        .as_ref()
        .and_then(|f| f.message.as_ref())
        .and_then(|m| m.document_message.as_ref())
    {
        return Some(Downloadable {
            kind: MediaType::Document,
            media_key: m.media_key.clone()?,
            direct_path: m.direct_path.clone(),
            url: m.url.clone(),
            mimetype: m.mimetype.clone(),
            file_name: m.file_name.clone(),
            file_length: m.file_length,
        });
    }
    None
}

/// An image message after the upload (`prepareWAMessageMedia`; no thumbnail, see the status file).
pub fn image_message(
    media: &EncryptedMedia,
    uploaded: &Uploaded,
    mimetype: &str,
    size: Option<(u32, u32)>,
    caption: Option<String>,
    now_seconds: i64,
) -> proto::message::ImageMessage {
    proto::message::ImageMessage {
        url: Some(uploaded.url.clone()),
        direct_path: Some(uploaded.direct_path.clone()),
        media_key: Some(media.media_key.to_vec()),
        file_enc_sha256: Some(media.file_enc_sha256.to_vec()),
        file_sha256: Some(media.file_sha256.to_vec()),
        file_length: Some(media.file_length),
        media_key_timestamp: Some(now_seconds),
        mimetype: Some(mimetype.to_string()),
        width: size.map(|s| s.0),
        height: size.map(|s| s.1),
        caption,
        ..Default::default()
    }
}

/// A document message after the upload.
pub fn document_message(
    media: &EncryptedMedia,
    uploaded: &Uploaded,
    mimetype: &str,
    file_name: &str,
    caption: Option<String>,
    now_seconds: i64,
) -> proto::message::DocumentMessage {
    proto::message::DocumentMessage {
        url: Some(uploaded.url.clone()),
        direct_path: Some(uploaded.direct_path.clone()),
        media_key: Some(media.media_key.to_vec()),
        file_enc_sha256: Some(media.file_enc_sha256.to_vec()),
        file_sha256: Some(media.file_sha256.to_vec()),
        file_length: Some(media.file_length),
        media_key_timestamp: Some(now_seconds),
        mimetype: Some(mimetype.to_string()),
        file_name: Some(file_name.to_string()),
        caption,
        ..Default::default()
    }
}

fn media_retry_key(media_key: &[u8]) -> Vec<u8> {
    hkdf(media_key, 32, None, b"WhatsApp Media Retry Notification")
}

/// `encryptMediaRetryRequest` with a given IV (`media_retry_request` makes a random one).
pub fn media_retry_request_with_iv(
    key: &crate::message::MessageKey,
    media_key: &[u8],
    me_id: &str,
    iv: [u8; 12],
) -> Result<Node, MediaError> {
    let receipt = proto::ServerErrorReceipt {
        stanza_id: Some(key.id.clone()),
    }
    .encode_to_vec();
    let ciphertext =
        aes_gcm_encrypt(&media_retry_key(media_key), &iv, &receipt, key.id.as_bytes()).map_err(MediaError::other)?;
    let mut rmr = Node::new("rmr")
        .attr("jid", key.remote_jid.clone())
        .attr("from_me", key.from_me.to_string());
    if let Some(participant) = &key.participant {
        rmr = rmr.attr("participant", participant.clone());
    }
    Ok(Node::new("receipt")
        .attr("id", key.id.clone())
        .attr("to", jid_normalized_user(me_id))
        .attr("type", "server-error")
        .children(vec![
            Node::new("encrypt").children(vec![
                Node::new("enc_p").bytes(ciphertext),
                Node::new("enc_iv").bytes(iv.to_vec()),
            ]),
            rmr,
        ]))
}

pub fn media_retry_request(key: &crate::message::MessageKey, media_key: &[u8], me_id: &str) -> Result<Node, MediaError> {
    media_retry_request_with_iv(key, media_key, me_id, random_bytes::<12>())
}

/// A `mediaretry` notification: the message id and the new direct path, or the error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRetry {
    pub id: String,
    pub remote_jid: String,
    pub result: Result<(Vec<u8>, Vec<u8>), String>,
}

/// `decodeMediaRetryNode`.
pub fn decode_media_retry(node: &Node) -> MediaRetry {
    let id = node.get_attr("id").unwrap_or_default().to_string();
    let remote_jid = node
        .child("rmr")
        .and_then(|r| r.get_attr("jid"))
        .unwrap_or_default()
        .to_string();
    let result = if let Some(error) = node.child("error") {
        Err(format!(
            "Failed to re-upload media ({})",
            error.get_attr("code").unwrap_or_default()
        ))
    } else {
        let encrypt = node.child("encrypt");
        match (
            encrypt.and_then(|e| e.child_bytes("enc_p")),
            encrypt.and_then(|e| e.child_bytes("enc_iv")),
        ) {
            (Some(ciphertext), Some(iv)) => Ok((ciphertext.to_vec(), iv.to_vec())),
            _ => Err("Failed to re-upload media (missing ciphertext)".into()),
        }
    };
    MediaRetry { id, remote_jid, result }
}

/// `decryptMediaRetryData`: the new direct path, or why the phone could not upload again.
pub fn decrypt_media_retry(ciphertext: &[u8], iv: &[u8], media_key: &[u8], id: &str) -> Result<String, MediaError> {
    let plain = aes_gcm_decrypt(&media_retry_key(media_key), iv, ciphertext, id.as_bytes())
        .map_err(|_| MediaError::other("the media retry answer did not decrypt"))?;
    let notification = proto::MediaRetryNotification::decode(plain.as_slice()).map_err(MediaError::other)?;
    match notification.result {
        // SUCCESS = 1
        Some(1) => notification
            .direct_path
            .ok_or_else(|| MediaError::other("the media retry answer has no path")),
        other => Err(MediaError::Other(format!("the phone did not upload the media again ({other:?})"))),
    }
}

/// The base64 of a file hash, as stored in messages and logs.
pub fn hash_b64(hash: &[u8]) -> String {
    B64.encode(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypts_and_decrypts() {
        let plain = b"a photo of the whiteboard".repeat(40);
        let media = encrypt_media(&plain, MediaType::Image).unwrap();
        assert_eq!(media.data.len() % 16, MAC_LENGTH);
        let keys = media_keys(&media.media_key, MediaType::Image).unwrap();
        assert_eq!(decrypt_media(&media.data, &keys).unwrap(), plain);
        let mut broken = media.data.clone();
        broken[3] ^= 1;
        assert!(matches!(decrypt_media(&broken, &keys), Err(MediaError::Mac)));
        let other = media_keys(&media.media_key, MediaType::Document).unwrap();
        assert!(matches!(decrypt_media(&media.data, &other), Err(MediaError::Mac)));
    }

    #[test]
    fn urls() {
        assert_eq!(upload_token(&[0xfb, 0xff, 0x01]), "-_8B");
        assert_eq!(
            download_url(Some("/v/t62/abc"), Some("https://mmg.whatsapp.net/d/f/x.enc")).unwrap(),
            "https://mmg.whatsapp.net/v/t62/abc"
        );
        assert_eq!(download_url(Some("/p"), None).unwrap(), "https://mmg.whatsapp.net/p");
        assert_eq!(
            download_url(None, Some("https://media-fra3-1.cdn.whatsapp.net/x")).unwrap(),
            "https://media-fra3-1.cdn.whatsapp.net/x"
        );
        assert_eq!(download_url(Some("/p"), Some("https://h.example/x")).unwrap(), "https://mmg.whatsapp.net/p");
        for other in [
            "https://h.example/x",
            "https://notwhatsapp.net/x",
            "https://whatsapp.net.example/x",
            "http://mmg.whatsapp.net/x",
            "https://mmg.whatsapp.net:8443/x",
        ] {
            assert_eq!(download_url(None, Some(other)), None, "{other}");
        }
        assert_eq!(download_url(Some("@h.example/x"), None), None);
        assert_eq!(download_url(Some(".h.example/x"), None), None);
        assert_eq!(download_url(None, None), None);
    }

    #[test]
    fn media_retry_round_trip() {
        let key = crate::message::MessageKey {
            remote_jid: "1@s.whatsapp.net".into(),
            id: "ABC".into(),
            ..Default::default()
        };
        let media_key = [9u8; 32];
        let node = media_retry_request_with_iv(&key, &media_key, "2:3@s.whatsapp.net", [1; 12]).unwrap();
        assert_eq!(node.get_attr("to"), Some("2@s.whatsapp.net"));
        assert_eq!(node.child("rmr").unwrap().get_attr("from_me"), Some("false"));
        // The phone's answer.
        let answer = proto::MediaRetryNotification {
            stanza_id: Some("ABC".into()),
            direct_path: Some("/v/new".into()),
            result: Some(1),
            ..Default::default()
        }
        .encode_to_vec();
        let ciphertext = aes_gcm_encrypt(&media_retry_key(&media_key), &[2; 12], &answer, b"ABC").unwrap();
        let notification = Node::new("notification")
            .attr("id", "ABC")
            .attr("type", "mediaretry")
            .children(vec![
                Node::new("encrypt").children(vec![
                    Node::new("enc_p").bytes(ciphertext),
                    Node::new("enc_iv").bytes(vec![2; 12]),
                ]),
                Node::new("rmr").attr("jid", "1@s.whatsapp.net"),
            ]);
        let retry = decode_media_retry(&notification);
        let (c, iv) = retry.result.unwrap();
        assert_eq!(decrypt_media_retry(&c, &iv, &media_key, "ABC").unwrap(), "/v/new");
    }
}
