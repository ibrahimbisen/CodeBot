use codebot_account::http::{BundledRootsFirst, FetchError, HttpTransport, Request, Transport};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

fn server_with_its_own_certificate() -> Url {
    let own = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(own.key_pair.serialize_der()));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![own.cert.der().clone()], key)
        .unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut socket in listener.incoming().flatten() {
            let mut tls = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
            let mut stream = rustls::Stream::new(&mut tls, &mut socket);
            let _ = stream.read(&mut [0; 1024]);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        }
    });
    Url::parse(&format!("https://localhost:{port}/health/live")).unwrap()
}

async fn reason(transport: impl Transport, url: &Url) -> String {
    match transport.fetch(Request::new("GET", url.clone(), Duration::from_secs(20))).await {
        Err(FetchError::Network(Some(reason))) => reason,
        answer => panic!("{answer:?}"),
    }
}

#[tokio::test]
async fn a_certificate_of_an_unknown_authority_is_refused_with_its_reason() {
    let url = server_with_its_own_certificate();
    let system = reason(HttpTransport::new(), &url).await;
    assert!(system.starts_with("ERR_CERT_"), "{system}");
    assert_eq!(reason(BundledRootsFirst::default(), &url).await, "ERR_CERT_AUTHORITY_INVALID");
}
