use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::collections::HashSet;
use std::path::Path;

pub const FILE: &str = "agent-certificates.pem";
const VARIABLE: &str = "SSL_CERT_FILE";
const OWN_VARIABLES: [&str; 2] = [VARIABLE, "SSL_CERT_DIR"];

pub struct AgentCertificates(Option<(String, String)>);

impl AgentCertificates {
    pub fn read(user_data: &Path) -> Self {
        let has_own = OWN_VARIABLES.iter().any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
        Self(if has_own { None } else { give(&user_data.join(FILE), &added_roots()) })
    }

    pub fn environment(&self) -> Option<(String, String)> {
        self.0.clone()
    }
}

fn give(file: &Path, added: &[Vec<u8>]) -> Option<(String, String)> {
    let content = bundle(added)?;
    if std::fs::read(file).ok().as_deref() != Some(content.as_bytes())
        && let Err(error) = crate::prefs::files::write_atomically(file, content.as_bytes())
    {
        tracing::warn!(error = %error.message, "The agents do not get the root certificates of the system.");
        return None;
    }
    Some((VARIABLE.to_owned(), file.to_string_lossy().into_owned()))
}

fn bundle(added: &[Vec<u8>]) -> Option<String> {
    let public: HashSet<&[u8]> = webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().map(AsRef::as_ref).collect();
    let mut seen = public.clone();
    let own: Vec<&[u8]> = added.iter().map(Vec::as_slice).filter(|der| seen.insert(der)).collect();
    if own.is_empty() {
        return None;
    }
    let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().map(AsRef::as_ref).chain(own);
    Some(roots.map(pem).collect())
}

fn pem(der: &[u8]) -> String {
    let encoded = STANDARD.encode(der);
    let mut text = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in encoded.as_bytes().chunks(64) {
        text.push_str(&String::from_utf8_lossy(line));
        text.push('\n');
    }
    text.push_str("-----END CERTIFICATE-----\n");
    text
}

#[cfg(target_os = "macos")]
fn added_roots() -> Vec<Vec<u8>> {
    use security_framework::trust_settings::{Domain, TrustSettings, TrustSettingsForCertificate};
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    for domain in [Domain::User, Domain::Admin] {
        let settings = TrustSettings::new(domain);
        let Ok(certificates) = settings.iter() else { continue };
        for certificate in certificates {
            let trusted = matches!(
                settings.tls_trust_settings_for_certificate(&certificate),
                Ok(None | Some(TrustSettingsForCertificate::TrustRoot | TrustSettingsForCertificate::TrustAsRoot))
            );
            let der = certificate.to_der();
            if seen.insert(der.clone()) && trusted {
                roots.push(der);
            }
        }
    }
    roots
}

#[cfg(not(target_os = "macos"))]
fn added_roots() -> Vec<Vec<u8>> {
    rustls_native_certs::load_native_certs().certs.iter().map(|certificate| certificate.as_ref().to_vec()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_without_own_roots_gives_the_agents_nothing() {
        let public = webpki_root_certs::TLS_SERVER_ROOT_CERTS[0].as_ref().to_vec();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(FILE);
        assert_eq!(give(&file, &[]), None);
        assert_eq!(give(&file, &[public]), None);
        assert!(!file.exists());
    }

    #[test]
    fn the_file_has_the_public_roots_and_the_own_root_once() {
        let own = b"the root certificate of a company network, long enough for more than one line of the file".to_vec();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(FILE);
        let given = give(&file, &[own.clone(), own.clone()]).expect("a variable");
        assert_eq!(given, ("SSL_CERT_FILE".to_owned(), file.to_string_lossy().into_owned()));
        let text = std::fs::read_to_string(&file).unwrap();
        let public = webpki_root_certs::TLS_SERVER_ROOT_CERTS.len();
        assert_eq!(text.matches("-----BEGIN CERTIFICATE-----\n").count(), public + 1);
        assert!(text.lines().all(|line| line.len() <= 64));
        let last: String = text.rsplit("-----BEGIN CERTIFICATE-----\n").next().unwrap().lines().filter(|line| !line.starts_with('-')).collect();
        assert_eq!(STANDARD.decode(last).unwrap(), own);
        let written = std::fs::metadata(&file).unwrap().modified().unwrap();
        assert!(give(&file, &[own]).is_some());
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), written, "the same file is not written again");
    }
}
