//! The Mac's Contacts for the "add people" fields, and the "Share" buttons that open Messages or Mail.
//!
//! Privacy rules: the app reads the Contacts only when the user types in a people field, one search at a time. It
//! keeps no copy, sends nothing over the network, writes nothing to a log, and answers only the main window and the
//! chat windows of this computer. A remote client, the web client and the agents have no way to call these commands.
//! The macOS permission dialog shows only after `shell_contacts_ask`, which the page calls after a click.
use std::collections::HashMap;

use serde::Serialize;
use tauri::Webview;

use crate::shell;

const RESULT_LIMIT: usize = 12;
const PHOTO_LIMIT: usize = 6;
const SHARE_BODY_LIMIT: usize = 1500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawContact {
    pub id: String,
    pub name: String,
    pub emails: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContactEntry {
    pub name: Option<String>,
    pub email: String,
    pub photo: Option<String>,
    #[serde(skip)]
    id: String,
}

fn guard(webview: &Webview) -> Result<(), String> {
    if shell::is_app_window(webview.label()) { Ok(()) } else { Err("Rejected request outside the app windows.".to_owned()) }
}

pub fn rank_matches(contacts: &[RawContact], query: &str, limit: usize) -> Vec<ContactEntry> {
    let typed = query.trim().to_lowercase();
    if typed.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(u8, ContactEntry)> = Vec::new();
    for contact in contacts {
        let name = contact.name.trim();
        let name_lower = name.to_lowercase();
        let name_rank = if name_lower.split_whitespace().any(|word| word.starts_with(&typed)) {
            Some(0)
        } else if name_lower.contains(&typed) {
            Some(1)
        } else {
            None
        };
        for email in &contact.emails {
            let address = email.trim().to_lowercase();
            if address.is_empty() || !address.contains('@') {
                continue;
            }
            let address_rank = if address.starts_with(&typed) {
                Some(0)
            } else if address.contains(&typed) {
                Some(1)
            } else {
                None
            };
            let Some(rank) = name_rank.into_iter().chain(address_rank).min() else { continue };
            found.push((
                rank,
                ContactEntry {
                    name: (!name.is_empty()).then(|| name.to_owned()),
                    email: address,
                    photo: None,
                    id: contact.id.clone(),
                },
            ));
        }
    }
    found.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.name.cmp(&right.1.name))
            .then_with(|| left.1.email.cmp(&right.1.email))
    });
    let mut seen = std::collections::HashSet::new();
    found.retain(|(_, entry)| seen.insert(entry.email.clone()));
    found.into_iter().take(limit).map(|(_, entry)| entry).collect()
}

fn status_text(value: &str) -> &'static str {
    match value {
        "allowed" => "allowed",
        "denied" => "denied",
        _ => "unknown",
    }
}

const TEST_STATUS_ENV: &str = "CODEBOT_SHELL_TEST_CONTACTS";

fn test_status() -> &'static str {
    status_text(std::env::var(TEST_STATUS_ENV).unwrap_or_default().trim())
}

fn test_contacts() -> Vec<RawContact> {
    let make = |id: &str, name: &str, emails: &[&str]| RawContact {
        id: id.to_owned(),
        name: name.to_owned(),
        emails: emails.iter().map(|email| (*email).to_owned()).collect(),
    };
    vec![
        make("t1", "Mehmet Yilmaz", &["mehmet@example.com", "mehmet.yilmaz@example.org"]),
        make("t2", "Meryem Kaya", &["meryem@example.com"]),
    ]
}

#[tauri::command]
pub async fn shell_contacts_status(webview: Webview) -> Result<&'static str, String> {
    guard(&webview)?;
    if shell::test_mode() {
        return Ok(test_status());
    }
    tokio::task::spawn_blocking(platform::status).await.map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn shell_contacts_ask(webview: Webview) -> Result<&'static str, String> {
    guard(&webview)?;
    if shell::test_mode() {
        return Ok(match test_status() {
            "unknown" => "allowed",
            other => other,
        });
    }
    tokio::task::spawn_blocking(platform::ask).await.map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn shell_contacts_find(webview: Webview, query: String) -> Result<Vec<ContactEntry>, String> {
    guard(&webview)?;
    if query.trim().is_empty() || query.len() > 200 {
        return Ok(Vec::new());
    }
    if shell::test_mode() {
        let mut found = if test_status() == "allowed" { rank_matches(&test_contacts(), &query, RESULT_LIMIT) } else { Vec::new() };
        for entry in &mut found {
            entry.photo = Some(TEST_PHOTO.to_owned()).filter(|_| entry.id == "t1");
        }
        return Ok(found);
    }
    tokio::task::spawn_blocking(move || {
        if platform::status() != "allowed" {
            return Ok(Vec::new());
        }
        let contacts = platform::read_all()?;
        let mut found = rank_matches(&contacts, &query, RESULT_LIMIT);
        let mut photos: HashMap<String, Option<String>> = HashMap::new();
        for entry in found.iter().take(PHOTO_LIMIT) {
            photos.entry(entry.id.clone()).or_insert_with(|| platform::photo(&entry.id));
        }
        for entry in &mut found {
            entry.photo = photos.get(&entry.id).cloned().flatten();
        }
        Ok(found)
    })
    .await
    .map_err(|error| error.to_string())?
}

const TEST_PHOTO: &str = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 80 80'%3E%3Crect width='80' height='80' fill='%238fb9c9'/%3E%3Ccircle cx='40' cy='32' r='14' fill='%23fbe3a1'/%3E%3C/svg%3E";

fn encode(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, percent_encoding::NON_ALPHANUMERIC).to_string()
}

pub fn share_url(kind: &str, to: Option<&str>, subject: &str, body: &str) -> Result<String, String> {
    if body.trim().is_empty() || body.len() > SHARE_BODY_LIMIT || subject.len() > 300 {
        return Err("The text to share is empty or too long.".to_owned());
    }
    match kind {
        "messages" => Ok(format!("sms:&body={}", encode(body))),
        "mail" => {
            let recipient = match to.map(str::trim).filter(|value| !value.is_empty()) {
                Some(address) if address.matches('@').count() == 1 && !address.contains(|c: char| c.is_whitespace() || "?&#,;<>\"".contains(c)) => address,
                Some(_) => return Err("The email address is not valid.".to_owned()),
                None => "",
            };
            Ok(format!("mailto:{recipient}?subject={}&body={}", encode(subject), encode(body)))
        }
        _ => Err("Unknown way to share.".to_owned()),
    }
}

#[tauri::command]
pub async fn shell_share_link(
    webview: Webview,
    kind: String,
    to: Option<String>,
    subject: String,
    body: String,
) -> Result<(), String> {
    guard(&webview)?;
    let url = share_url(&kind, to.as_deref(), &subject, &body)?;
    if shell::test_mode() {
        return Ok(());
    }
    platform::open(&url)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod platform {
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    use base64::Engine;
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSArray, NSData, NSString};

    use super::RawContact;

    #[link(name = "Contacts", kind = "framework")]
    unsafe extern "C" {}

    const ASK_LIMIT: Duration = Duration::from_secs(600);
    const PHOTO_BYTES_LIMIT: usize = 200_000;

    fn store() -> Option<Retained<AnyObject>> {
        let class = AnyClass::get(c"CNContactStore")?;
        let store: Option<Retained<AnyObject>> = unsafe { msg_send![class, new] };
        store
    }

    pub fn status() -> &'static str {
        let Some(class) = AnyClass::get(c"CNContactStore") else { return "denied" };
        let value: isize = unsafe { msg_send![class, authorizationStatusForEntityType: 0isize] };
        match value {
            0 => "unknown",
            3 | 4 => "allowed",
            _ => "denied",
        }
    }

    pub fn ask() -> &'static str {
        if status() != "unknown" {
            return status();
        }
        let Some(store) = store() else { return "denied" };
        let (sender, receiver) = mpsc::channel::<bool>();
        let sender = Mutex::new(Some(sender));
        let handler = RcBlock::new(move |granted: Bool, _error: *mut AnyObject| {
            if let Some(sender) = sender.lock().ok().and_then(|mut held| held.take()) {
                let _ = sender.send(granted.as_bool());
            }
        });
        let () = unsafe { msg_send![&*store, requestAccessForEntityType: 0isize, completionHandler: &*handler] };
        match receiver.recv_timeout(ASK_LIMIT) {
            Ok(true) => "allowed",
            _ => status(),
        }
    }

    fn text(value: *mut AnyObject) -> String {
        if value.is_null() {
            return String::new();
        }
        let string = unsafe { &*(value as *const NSString) };
        string.to_string()
    }

    fn keys(names: &[&str]) -> Retained<NSArray<NSString>> {
        let strings: Vec<Retained<NSString>> = names.iter().map(|name| NSString::from_str(name)).collect();
        NSArray::from_retained_slice(&strings)
    }

    pub fn read_all() -> Result<Vec<RawContact>, String> {
        let store = store().ok_or_else(|| "Contacts is not available on this Mac.".to_owned())?;
        let class = AnyClass::get(c"CNContactFetchRequest").ok_or_else(|| "Contacts is not available on this Mac.".to_owned())?;
        let fetch_keys = keys(&["givenName", "familyName", "nickname", "organizationName", "emailAddresses"]);
        let allocated: Allocated<AnyObject> = unsafe { msg_send![class, alloc] };
        let request: Option<Retained<AnyObject>> = unsafe { msg_send![allocated, initWithKeysToFetch: &*fetch_keys] };
        let request = request.ok_or_else(|| "Contacts could not start a search.".to_owned())?;
        let collected = std::cell::RefCell::new(Vec::<RawContact>::new());
        let block = RcBlock::new(|contact: *mut AnyObject, _stop: *mut Bool| {
            if contact.is_null() {
                return;
            }
            let contact = unsafe { &*contact };
            let given: *mut AnyObject = unsafe { msg_send![contact, givenName] };
            let family: *mut AnyObject = unsafe { msg_send![contact, familyName] };
            let nickname: *mut AnyObject = unsafe { msg_send![contact, nickname] };
            let organization: *mut AnyObject = unsafe { msg_send![contact, organizationName] };
            let id: *mut AnyObject = unsafe { msg_send![contact, identifier] };
            let labeled: *mut AnyObject = unsafe { msg_send![contact, emailAddresses] };
            let mut emails = Vec::new();
            if !labeled.is_null() {
                let count: usize = unsafe { msg_send![labeled, count] };
                for index in 0..count {
                    let item: *mut AnyObject = unsafe { msg_send![labeled, objectAtIndex: index] };
                    if item.is_null() {
                        continue;
                    }
                    let value: *mut AnyObject = unsafe { msg_send![item, value] };
                    let address = text(value);
                    if !address.is_empty() {
                        emails.push(address);
                    }
                }
            }
            if emails.is_empty() {
                return;
            }
            let person = [text(given), text(family)].iter().filter(|part| !part.is_empty()).cloned().collect::<Vec<_>>().join(" ");
            let name = [person, text(nickname), text(organization)].into_iter().find(|part| !part.is_empty()).unwrap_or_default();
            collected.borrow_mut().push(RawContact { id: text(id), name, emails });
        });
        let failure: *mut *mut AnyObject = std::ptr::null_mut();
        let ok: Bool = unsafe { msg_send![&*store, enumerateContactsWithFetchRequest: &*request, error: failure, usingBlock: &*block] };
        if !ok.as_bool() {
            return Err("Contacts could not be read.".to_owned());
        }
        Ok(collected.take())
    }

    pub fn photo(id: &str) -> Option<String> {
        let store = store()?;
        let wanted = keys(&["thumbnailImageData"]);
        let identifier = NSString::from_str(id);
        let contact: *mut AnyObject = unsafe {
            msg_send![&*store, unifiedContactWithIdentifier: &*identifier, keysToFetch: &*wanted, error: std::ptr::null_mut::<*mut AnyObject>()]
        };
        if contact.is_null() {
            return None;
        }
        let data: Option<Retained<NSData>> = unsafe { msg_send![contact, thumbnailImageData] };
        let bytes = data?.to_vec();
        if bytes.is_empty() || bytes.len() > PHOTO_BYTES_LIMIT {
            return None;
        }
        let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { "image/png" } else { "image/jpeg" };
        Some(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
    }

    pub fn open(url: &str) -> Result<(), String> {
        std::process::Command::new("/usr/bin/open")
            .arg(url)
            .status()
            .map_err(|error| error.to_string())
            .and_then(|status| if status.success() { Ok(()) } else { Err("This Mac could not open the app.".to_owned()) })
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::RawContact;

    pub fn status() -> &'static str {
        "denied"
    }
    pub fn ask() -> &'static str {
        "denied"
    }
    pub fn read_all() -> Result<Vec<RawContact>, String> {
        Ok(Vec::new())
    }
    pub fn photo(_id: &str) -> Option<String> {
        None
    }
    pub fn open(_url: &str) -> Result<(), String> {
        Err("Sharing is not supported on this system yet.".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_contact_with_two_emails_gives_two_entries() {
        let found = rank_matches(&test_contacts(), "mehm", 12);
        assert_eq!(found.iter().map(|entry| entry.email.as_str()).collect::<Vec<_>>(), ["mehmet.yilmaz@example.org", "mehmet@example.com"]);
        assert!(found.iter().all(|entry| entry.name.as_deref() == Some("Mehmet Yilmaz")));
    }

    #[test]
    fn nothing_matches_an_empty_or_unknown_query() {
        assert!(rank_matches(&test_contacts(), "  ", 12).is_empty());
        assert!(rank_matches(&test_contacts(), "zzz", 12).is_empty());
    }

    #[test]
    fn the_limit_holds() {
        assert_eq!(rank_matches(&test_contacts(), "example", 2).len(), 2);
    }

    #[test]
    fn share_urls_are_built_and_checked() {
        assert_eq!(share_url("messages", None, "", "Hi there"), Ok("sms:&body=Hi%20there".to_owned()));
        assert_eq!(
            share_url("mail", Some("a@b.co"), "S", "B&C"),
            Ok("mailto:a@b.co?subject=S&body=B%26C".to_owned())
        );
        assert!(share_url("mail", Some("a@b.co?cc=x@y.z"), "S", "B").is_err());
        assert!(share_url("other", None, "", "B").is_err());
        assert!(share_url("messages", None, "", " ").is_err());
    }
}
