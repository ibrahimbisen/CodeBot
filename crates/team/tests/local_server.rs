//! The local server of the Team API and the computers that ask it.
use std::sync::Arc;
use std::time::Duration;

use codebot_team::server::{Handler, HandlerFuture, HttpRequest, HttpResponse, listen_loopback};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::Notify;

#[derive(Default)]
struct Slow {
    started: Arc<Notify>,
    done: Arc<Notify>,
}

impl Handler for Slow {
    fn handle(&self, _: HttpRequest) -> HandlerFuture {
        let (started, done) = (Arc::clone(&self.started), Arc::clone(&self.done));
        Box::pin(async move {
            started.notify_one();
            tokio::time::sleep(Duration::from_millis(200)).await;
            done.notify_one();
            HttpResponse { status: 204, headers: Vec::new(), body: Vec::new(), accept: None }
        })
    }
}

#[tokio::test]
async fn the_work_of_a_request_goes_on_when_the_client_does_not_wait() {
    let slow = Slow::default();
    let (started, done) = (Arc::clone(&slow.started), Arc::clone(&slow.done));
    let server = listen_loopback(Arc::new(slow), None).await.unwrap();
    let mut client = TcpStream::connect(("127.0.0.1", server.port())).await.unwrap();
    client.write_all(b"POST /v1/work HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    started.notified().await;
    drop(client);
    tokio::time::timeout(Duration::from_secs(5), done.notified()).await.expect("the work goes on");
}
