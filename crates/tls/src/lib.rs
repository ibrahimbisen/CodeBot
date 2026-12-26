pub mod tcp;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme};
use rustls_platform_verifier::{BuilderVerifierExt, Verifier};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use ureq::tls::{RootCerts, TlsConfig};

struct Trust {
    system: bool,
    config: Arc<ClientConfig>,
}

static BUNDLED_ROOTS_FIRST: AtomicBool = AtomicBool::new(false);

#[allow(deprecated)]
static TRUST: LazyLock<Trust> = LazyLock::new(|| {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = || {
        ClientConfig::builder_with_provider(Arc::clone(&provider)).with_safe_default_protocol_versions().expect("TLS versions")
    };
    if BUNDLED_ROOTS_FIRST.load(Ordering::Acquire) {
        let check = Arc::new(BundledRootsFirst::new(&provider));
        let config = builder().dangerous().with_custom_certificate_verifier(check).with_no_client_auth();
        return Trust { system: false, config: Arc::new(config) };
    }
    match builder().with_platform_verifier() {
        Ok(config) => Trust { system: true, config: Arc::new(config.with_no_client_auth()) },
        Err(_) => {
            let config = builder().with_root_certificates(bundled_roots()).with_no_client_auth();
            Trust { system: false, config: Arc::new(config) }
        }
    }
});

fn bundled_roots() -> RootCertStore {
    RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() }
}

#[derive(Debug)]
struct BundledRootsFirst {
    bundled: Arc<WebPkiServerVerifier>,
    system: Option<Verifier>,
}

impl BundledRootsFirst {
    fn new(provider: &Arc<CryptoProvider>) -> Self {
        let bundled = WebPkiServerVerifier::builder_with_provider(Arc::new(bundled_roots()), Arc::clone(provider));
        Self { bundled: bundled.build().expect("bundled roots"), system: Verifier::new(Arc::clone(provider)).ok() }
    }
}

impl ServerCertVerifier for BundledRootsFirst {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let checked = self.bundled.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now);
        match (&checked, &self.system) {
            (Err(Error::InvalidCertificate(_)), Some(system)) => {
                system.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now).or(checked)
            }
            _ => checked,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.bundled.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.bundled.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.bundled.supported_verify_schemes()
    }
}

pub fn use_bundled_roots_first() {
    BUNDLED_ROOTS_FIRST.store(true, Ordering::Release);
}

pub fn for_ureq() -> TlsConfig {
    let roots = if TRUST.system { RootCerts::PlatformVerifier } else { RootCerts::WebPki };
    TlsConfig::builder().root_certs(roots).build()
}

pub fn for_rustls() -> Arc<ClientConfig> {
    Arc::clone(&TRUST.config)
}
