use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use super::super::stream::Context;
use super::{CMClockGetHostTimeClock, CMClockGetTime, CmTime, Video};

const STILL_AFTER: Duration = Duration::from_millis(250);
const SHARP_PAUSE: Duration = Duration::from_millis(120);
const SHARP_FRAMES: u32 = 4;
const WATCH_PAUSE: Duration = Duration::from_millis(40);

pub(super) struct Still {
    moved: Mutex<Instant>,
    sharp: AtomicU32,
}

impl Default for Still {
    fn default() -> Self {
        Self { moved: Mutex::new(Instant::now()), sharp: AtomicU32::new(0) }
    }
}

impl Still {
    pub fn moved(&self) {
        *self.moved.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
        self.sharp.store(0, Ordering::SeqCst);
    }

    pub fn due(&self, now: Instant) -> bool {
        let done = self.sharp.load(Ordering::SeqCst);
        if done >= SHARP_FRAMES {
            return false;
        }
        let quiet = now.saturating_duration_since(*self.moved.lock().unwrap_or_else(PoisonError::into_inner));
        if quiet < STILL_AFTER + SHARP_PAUSE * done {
            return false;
        }
        self.sharp.store(done + 1, Ordering::SeqCst);
        true
    }
}

impl Video {
    fn sharpen(&self) {
        if !self.still.due(Instant::now()) {
            return;
        }
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if session.session.is_null() || session.last.is_null() {
            return;
        }
        // SAFETY: the host clock is always there.
        let now = unsafe { CMClockGetTime(CMClockGetHostTimeClock()) };
        let time = match session.last_time {
            Some(last) if last.timescale == now.timescale && last.value >= now.value => CmTime { value: last.value + 1, ..last },
            _ => now,
        };
        session.last_time = Some(time);
        let pixels = session.last;
        self.encode(&mut session, pixels, time);
    }
}

pub fn watch(context: Weak<Context>) {
    let _ = std::thread::Builder::new().name("remote-screen-still".into()).spawn(move || {
        loop {
            std::thread::sleep(WATCH_PAUSE);
            let Some(context) = context.upgrade() else { break };
            if context.stopped.load(Ordering::SeqCst) {
                break;
            }
            if let Some(video) = &context.video {
                video.sharpen();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_still_picture_gets_some_sharp_frames_and_then_no_more() {
        let still = Still::default();
        still.moved();
        let start = *still.moved.lock().unwrap();
        assert!(!still.due(start + Duration::from_millis(100)), "a picture that just moved is not still");
        assert!(still.due(start + Duration::from_millis(300)));
        assert!(!still.due(start + Duration::from_millis(310)), "the next sharp frame waits");
        let mut frames = 1;
        for step in 0..100 {
            if still.due(start + Duration::from_millis(320 + step * 40)) {
                frames += 1;
            }
        }
        assert_eq!(frames, SHARP_FRAMES);
        still.moved();
        let again = *still.moved.lock().unwrap();
        assert!(!still.due(again));
        assert!(still.due(again + Duration::from_secs(1)), "a new move starts the count again");
    }
}
