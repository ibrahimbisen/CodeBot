//! Screencast: Page.startScreencast frames, acknowledged at once, paced like the TS pacer
//! (at most one frame per 33 ms, the newest frame wins), delivered to a callback.
use crate::{
    Res,
    cdp::Cdp,
    pacing::{FramePacer, MIN_INTERVAL},
    tab::Tab,
};
use base64::Engine;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub struct ScreencastOpts {
    pub quality: u8,
    pub max_width: u32,
    pub max_height: u32,
    pub min_interval: Duration,
}

impl Default for ScreencastOpts {
    fn default() -> Self {
        Self {
            quality: 60,
            max_width: 1280,
            max_height: 800,
            min_interval: MIN_INTERVAL,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub sequence: u64,
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// The JPEG bytes (a live view frame shared with the Team API's views without a copy).
impl AsRef<[u8]> for Frame {
    fn as_ref(&self) -> &[u8] {
        &self.jpeg
    }
}

/// How long the page may take to end its cast or to take an acknowledgement.
const ANSWER_LIMIT: Duration = Duration::from_secs(2);

/// A running cast that can start again: Chrome sends a frame only when the page changes, and one at the start. A reader
/// that comes later gets its first frame with this.
#[derive(Clone)]
pub struct Recast {
    cdp: Cdp,
    session: String,
    options: Value,
    token: CancellationToken,
}

impl Recast {
    async fn start(&self) -> Res<()> {
        self.cdp.send("Page.startScreencast", self.options.clone(), Some(&self.session)).await.map(|_| ())
    }

    async fn stop(&self) {
        let _ = self.cdp.send_timeout("Page.stopScreencast", json!({}), Some(&self.session), ANSWER_LIMIT).await;
    }

    /// Stops and starts the cast; its readers stay.
    pub async fn run(&self) -> Res<()> {
        self.stop().await;
        if self.token.is_cancelled() { Ok(()) } else { self.start().await }
    }
}

pub struct Screencast {
    cast: Recast,
    task: Option<JoinHandle<()>>,
    pub frames_received: Arc<AtomicU64>,
}

impl Screencast {
    pub async fn start(
        tab: &Tab,
        o: ScreencastOpts,
        on_frame: impl Fn(Frame) + Send + Sync + 'static,
    ) -> Res<Screencast> {
        let cdp: Cdp = tab.cdp().clone();
        let session = tab.session().to_string();
        let mut rx = cdp.subscribe();
        let token = tab.token().child_token();
        let received = Arc::new(AtomicU64::new(0));
        let seq = Arc::new(AtomicU64::new(0));
        let pacer = FramePacer::new(o.min_interval, move |mut f: Frame| {
            f.sequence = seq.fetch_add(1, Ordering::Relaxed) + 1;
            on_frame(f);
        });
        let cast = Recast {
            cdp: cdp.clone(),
            session: session.clone(),
            options: json!({"format": "jpeg", "quality": o.quality, "maxWidth": o.max_width, "maxHeight": o.max_height, "everyNthFrame": 1}),
            token: token.clone(),
        };
        let (t2, c2, s2, r2, again) = (
            token.clone(),
            cdp.clone(),
            session.clone(),
            received.clone(),
            cast.clone(),
        );
        let task = tokio::spawn(async move {
            loop {
                let e = tokio::select! {
                    _ = t2.cancelled() => break,
                    e = rx.recv() => match e {
                        Ok(e) => e,
                        // A lost frame has no acknowledgement, and Chrome waits for it.
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            let _ = again.run().await;
                            continue;
                        }
                        Err(_) => break,
                    },
                };
                if e.method != "Page.screencastFrame" || e.session_id.as_deref() != Some(&s2) {
                    continue;
                }
                // Ack first so Chrome keeps sending, then decode and pace.
                let _ = c2
                    .send_timeout(
                        "Page.screencastFrameAck",
                        json!({"sessionId": e.params["sessionId"]}),
                        Some(&s2),
                        ANSWER_LIMIT,
                    )
                    .await;
                let Some(data) = e.params["data"].as_str().filter(|d| !d.is_empty()) else {
                    continue;
                };
                let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(data) else {
                    continue;
                };
                r2.fetch_add(1, Ordering::Relaxed);
                let m = &e.params["metadata"];
                pacer.offer(Frame {
                    sequence: 0,
                    jpeg,
                    width: m["deviceWidth"].as_f64().unwrap_or(1.0).round().max(1.0) as u32,
                    height: m["deviceHeight"].as_f64().unwrap_or(1.0).round().max(1.0) as u32,
                });
            }
            pacer.stop();
        });
        if let Err(e) = cast.start().await {
            token.cancel();
            let _ = task.await;
            return Err(e);
        }
        Ok(Screencast {
            cast,
            task: Some(task),
            frames_received: received,
        })
    }

    pub fn recast(&self) -> Recast {
        self.cast.clone()
    }

    pub async fn stop(mut self) {
        self.cast.stop().await;
        self.cast.token.cancel();
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
    }
}

impl Drop for Screencast {
    fn drop(&mut self) {
        self.cast.token.cancel();
        if let Some(t) = self.task.take() {
            t.abort();
        }
    }
}
