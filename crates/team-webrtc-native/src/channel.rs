use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::{Notify, mpsc};
use webrtc::data_channel::RTCDataChannel;
use webrtc::data_channel::data_channel_state::RTCDataChannelState;

use crate::framing::Frame;

const LOW_BYTES: usize = 64 * 1024;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(60);

pub const NOT_OPEN: &str = "error.remote.channelNotOpen";
pub const BACKPRESSURE: &str = "error.remote.channelBackpressure";

pub type Done = Box<dyn FnOnce(Result<(), &'static str>) + Send>;

struct Job {
    frames: Vec<Frame>,
    done: Option<Done>,
}

pub struct Channel {
    pub data: Arc<RTCDataChannel>,
    jobs: mpsc::UnboundedSender<Job>,
}

impl Channel {
    pub async fn new(data: Arc<RTCDataChannel>, queue_bytes: usize) -> Self {
        let (jobs, mut receiver) = mpsc::unbounded_channel::<Job>();
        let low = Arc::new(Notify::new());
        data.set_buffered_amount_low_threshold(LOW_BYTES).await;
        let wake = Arc::clone(&low);
        data.on_buffered_amount_low(Box::new(move || {
            wake.notify_one();
            Box::pin(async {})
        }))
        .await;
        let channel = Arc::clone(&data);
        tokio::spawn(async move {
            while let Some(job) = receiver.recv().await {
                let result = write(&channel, &low, queue_bytes, job.frames).await;
                if let Some(done) = job.done {
                    done(result);
                }
            }
        });
        Self { data, jobs }
    }

    pub fn is_open(&self) -> bool {
        self.data.ready_state() == RTCDataChannelState::Open
    }

    pub fn send(&self, frames: Vec<Frame>, done: Option<Done>) {
        let _ = self.jobs.send(Job { frames, done });
    }

    pub fn close(&self) {
        let data = Arc::clone(&self.data);
        tokio::spawn(async move {
            let _ = data.close().await;
        });
    }
}

async fn write(channel: &RTCDataChannel, low: &Notify, queue_bytes: usize, frames: Vec<Frame>) -> Result<(), &'static str> {
    for frame in frames {
        while channel.ready_state() == RTCDataChannelState::Open && channel.buffered_amount().await > queue_bytes {
            tokio::time::timeout(DRAIN_TIMEOUT, low.notified()).await.map_err(|_| BACKPRESSURE)?;
        }
        if channel.ready_state() != RTCDataChannelState::Open {
            return Err(NOT_OPEN);
        }
        let sent = match frame {
            Frame::Text(text) => channel.send_text(text).await,
            Frame::Binary(bytes) => channel.send(&Bytes::from(bytes)).await,
        };
        sent.map_err(|_| NOT_OPEN)?;
    }
    Ok(())
}
