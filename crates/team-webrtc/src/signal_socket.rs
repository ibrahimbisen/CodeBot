use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

pub type SignalSocket = WebSocketStream<Box<dyn Stream>>;

pub async fn open(url: &str, config: Option<WebSocketConfig>) -> Result<SignalSocket, String> {
    let address = url::Url::parse(url).map_err(|_| "The Signal address is not valid.")?;
    let host = address.host_str().ok_or("The Signal address has no host.")?.trim_matches(['[', ']']).to_string();
    let port = address.port_or_known_default().ok_or("The Signal address has no port.")?;
    let tcp = codebot_tls::tcp::connect(&host, port).await.map_err(|error| error.to_string())?;
    let stream: Box<dyn Stream> = if address.scheme() == "wss" {
        let name = tokio_rustls::rustls::pki_types::ServerName::try_from(host).map_err(|error| error.to_string())?;
        let tls = tokio_rustls::TlsConnector::from(codebot_tls::for_rustls())
            .connect(name, tcp)
            .await
            .map_err(|error| error.to_string())?;
        Box::new(tls)
    } else {
        Box::new(tcp)
    };
    let (socket, _) =
        tokio_tungstenite::client_async_with_config(url, stream, config).await.map_err(|error| error.to_string())?;
    Ok(socket)
}
