mod channel;
mod framing;
mod network;
mod peer;
mod repair;
mod signal;

use std::sync::Arc;

use codebot_team_webrtc::page::{BoxFuture, PageHost, PageInbox, PageMessage, PagePort};
use tokio::sync::mpsc;

pub struct NativePageHost;

struct NativePort {
    events: mpsc::UnboundedSender<peer::Event>,
}

impl PagePort for NativePort {
    fn post(&self, message: PageMessage) -> Result<(), String> {
        self.events.send(peer::Event::Command(message)).map_err(|_| "The WebRTC peer stopped.".to_string())
    }

    fn close(&self) {
        let _ = self.events.send(peer::Event::Shutdown);
    }

    fn force_stop(&self) -> bool {
        false
    }
}

impl PageHost for NativePageHost {
    fn open(&self, inbox: PageInbox) -> BoxFuture<'_, Result<Arc<dyn PagePort>, String>> {
        Box::pin(async move {
            let events = peer::start(inbox);
            Ok(Arc::new(NativePort { events }) as Arc<dyn PagePort>)
        })
    }
}
