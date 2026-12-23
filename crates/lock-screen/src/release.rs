use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use minisign_verify::{PublicKey, Signature};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const RELEASE_KEY: &str = match option_env!("CODEBOT_LOCK_SCREEN_TEST_KEY") {
    Some(key) => key,
    None => "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEFBN0IwMjMxQUVFNTMwRUMKUldUc01PV3VNUUo3cXVsRjBzaGxubHhadzlQNXdZaTJhS2pLbUpYSFV3aEhyRHNmSUxRdkRaK0gK",
};
pub const RELEASE_FILE: &str = "app-release.json";
pub const SIGNATURE_FILE: &str = "app-release.json.sig";
pub const RELEASE_PRODUCT: &str = "codebot-windows-app";
pub const LARGEST_RELEASE_FILE: u64 = 64 * 1024;

const BUNDLE_MARKER: &[u8] = b"__TAURI_BUNDLE_TYPE_VAR_";
const BUNDLE_KIND_BYTES: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u64, u64, u64);

impl Version {
    pub fn of(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|part| part.bytes().all(|byte| byte.is_ascii_digit()).then(|| part.parse::<u64>().ok()).flatten());
        let version = Self(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }

    pub fn text(self) -> String {
        format!("{}.{}.{}", self.0, self.1, self.2)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    files: BTreeMap<String, String>,
}

impl Release {
    pub fn hash_of(&self, name: &str) -> Option<&str> {
        self.files.get(&name.to_lowercase()).map(String::as_str)
    }
}

fn text_of(encoded: &str) -> Option<String> {
    String::from_utf8(STANDARD.decode(encoded.trim()).ok()?).ok()
}

pub fn key_of(encoded: &str) -> Option<PublicKey> {
    PublicKey::decode(&text_of(encoded)?).ok()
}

pub fn verified(list: &[u8], signature: &str, key: &str) -> Option<Release> {
    let signature = Signature::decode(&text_of(signature)?).ok()?;
    key_of(key)?.verify(list, &signature, false).ok()?;
    let value: Value = serde_json::from_slice(list).ok()?;
    if value.get("product").and_then(Value::as_str) != Some(RELEASE_PRODUCT) {
        return None;
    }
    let version = Version::of(value.get("version")?.as_str()?)?;
    let files = value.get("files")?.as_object()?.iter().map(|(name, hash)| Some((name.to_lowercase(), hash.as_str()?.to_string()))).collect::<Option<_>>()?;
    Some(Release { version, files })
}

pub fn listed_hash(mut program: Vec<u8>) -> String {
    let mut from = 0;
    while let Some(found) = program[from..].windows(BUNDLE_MARKER.len()).position(|window| window == BUNDLE_MARKER) {
        let kind = from + found + BUNDLE_MARKER.len();
        if let Some(letters) = program.get_mut(kind..kind + BUNDLE_KIND_BYTES)
            && letters.iter().all(u8::is_ascii_uppercase)
        {
            letters.copy_from_slice(b"UNK");
        }
        from = kind;
    }
    Sha256::digest(&program).iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Cursor;

    use minisign::KeyPair;

    use super::*;

    pub(crate) fn signed(list: &str, keys: &KeyPair) -> String {
        let signature = minisign::sign(None, &keys.sk, Cursor::new(list.as_bytes()), None, None).unwrap();
        STANDARD.encode(signature.into_string())
    }

    pub(crate) fn public(keys: &KeyPair) -> String {
        STANDARD.encode(keys.pk.to_box().unwrap().into_string())
    }

    fn list(version: &str) -> String {
        format!(r#"{{"product":"{RELEASE_PRODUCT}","version":"{version}","files":{{"Codebot-Tauri-Shell.exe":"abc"}}}}"#)
    }

    #[test]
    fn only_a_list_with_the_right_signature_is_taken() {
        let keys = KeyPair::generate_unencrypted_keypair().unwrap();
        let other = KeyPair::generate_unencrypted_keypair().unwrap();
        let text = list("1.2.3");
        let signature = signed(&text, &keys);
        let release = verified(text.as_bytes(), &signature, &public(&keys)).unwrap();
        assert_eq!(release.version, Version(1, 2, 3));
        assert_eq!(release.hash_of("codebot-tauri-shell.exe"), Some("abc"));
        assert_eq!(verified(text.as_bytes(), &signature, &public(&other)), None);
        assert_eq!(verified(list("1.2.4").as_bytes(), &signature, &public(&keys)), None);
        assert_eq!(verified(text.as_bytes(), "", &public(&keys)), None);
        assert_eq!(verified(text.as_bytes(), &signed(&text, &other), &public(&keys)), None);
    }

    #[test]
    fn another_signed_file_is_not_a_list() {
        let keys = KeyPair::generate_unencrypted_keypair().unwrap();
        for text in [r#"{"version":"1.2.3","files":{}}"#.to_string(), list("1.2"), list("1.2.3-beta"), list("+1.2.3"), "MZ".into()] {
            assert_eq!(verified(text.as_bytes(), &signed(&text, &keys), &public(&keys)), None, "{text}");
        }
    }

    #[test]
    fn the_key_of_the_releases_is_a_key() {
        assert!(key_of(RELEASE_KEY).is_some());
    }

    #[test]
    fn versions_are_in_the_order_of_their_numbers() {
        assert!(Version::of("0.81.100") > Version::of("0.81.99"));
        assert!(Version::of("1.0.0") > Version::of("0.999.999"));
    }

    #[test]
    fn only_the_bundle_kind_is_left_out_of_the_hash() {
        let program = |kind: &str, rest: &str| listed_hash(format!("MZ __TAURI_BUNDLE_TYPE_VAR_{kind} {rest}").into_bytes());
        assert_eq!(program("UNK", "code"), program("NSS", "code"));
        assert_ne!(program("NSS", "code"), program("NSS", "c0de"));
        assert_ne!(program("NSS", "code"), program("n$s", "code"));
    }
}
