pub mod tcp;

use rustls::{ClientConfig, RootCertStore};
use rustls_platform_verifier::BuilderVerifierExt;
use std::sync::{Arc, LazyLock};
use ureq::tls::{RootCerts, TlsConfig};

struct Trust {
    system: bool,
    config: Arc<ClientConfig>,
}

#[allow(deprecated)]
static TRUST: LazyLock<Trust> = LazyLock::new(|| {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = || {
        ClientConfig::builder_with_provider(Arc::clone(&provider)).with_safe_default_protocol_versions().expect("TLS versions")
    };
    match builder().with_platform_verifier() {
        Ok(config) => Trust { system: true, config: Arc::new(config.with_no_client_auth()) },
        Err(_) => {
            let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            Trust { system: false, config: Arc::new(builder().with_root_certificates(roots).with_no_client_auth()) }
        }
    }
});

pub fn for_ureq() -> TlsConfig {
    let roots = if TRUST.system { RootCerts::PlatformVerifier } else { RootCerts::WebPki };
    TlsConfig::builder().root_certs(roots).build()
}

pub fn for_rustls() -> Arc<ClientConfig> {
    Arc::clone(&TRUST.config)
}
