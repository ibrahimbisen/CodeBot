//! The two ends of the split over in-memory pipes: no root, no login window, no screen.

use std::sync::atomic::AtomicUsize;

use serde_json::json;

use super::*;

#[derive(Default)]
struct Screen {
    log: Arc<Mutex<Vec<String>>>,
    streams: Arc<AtomicUsize>,
}

struct Guard(Arc<AtomicUsize>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Controls(Arc<Mutex<Vec<String>>>);

impl VideoControl for Controls {
    fn request_key_frame(&self) {
        self.0.lock().unwrap().push("key frame".into());
    }

    fn set_bitrate(&self, kbps: u32) {
        self.0.lock().unwrap().push(format!("bitrate {kbps}"));
    }
}

impl Screen {
    fn note(&self, text: String) {
        self.log.lock().unwrap().push(text);
    }
}

impl ScreenPort for Screen {
    fn displays(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async { vec![json!({ "id": "1" })] })
    }

    fn screen_allowed(&self) -> bool {
        true
    }

    fn input_allowed(&self) -> bool {
        true
    }

    fn ask_permissions(&self) {}

    fn keep_display_on(&self) -> StreamGuard {
        self.streams.fetch_add(1, Ordering::SeqCst);
        Box::new(Guard(Arc::clone(&self.streams)))
    }

    fn capture(&self, _display: String, width: u32) -> BoxFuture<'_, Result<CapturedFrame, String>> {
        Box::pin(async move { Ok(CapturedFrame { width, height: 1, jpeg: vec![7] }) })
    }

    fn stream(&self, _display: String, width: u32, fps: u32, sink: FrameSink) -> BoxFuture<'_, Result<StreamGuard, String>> {
        Box::pin(async move {
            self.note(format!("stream {width} {fps}"));
            self.streams.fetch_add(1, Ordering::SeqCst);
            let guard = Guard(Arc::clone(&self.streams));
            let feed = tokio::spawn(async move {
                loop {
                    if sink.send(Some(Arc::new(CapturedFrame { width: 2, height: 1, jpeg: vec![1, 2] }))).is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            });
            struct Feed(tokio::task::JoinHandle<()>, #[allow(dead_code)] Guard);
            impl Drop for Feed {
                fn drop(&mut self) {
                    self.0.abort();
                }
            }
            Ok(Box::new(Feed(feed, guard)) as StreamGuard)
        })
    }

    fn video(&self, _display: String, options: VideoOptions, sink: VideoSink) -> BoxFuture<'_, Result<VideoStream, String>> {
        Box::pin(async move {
            self.note(format!("video {} {} {}", options.max_width, options.fps, options.bitrate_kbps));
            let _ = sink.send(VideoFrame {
                width: 4,
                height: 2,
                key: true,
                description: Some(Arc::new(vec![9, 9])),
                data: vec![3, 4, 5],
            });
            Ok(VideoStream { guard: Box::new(sink), control: Arc::new(Controls(Arc::clone(&self.log))) })
        })
    }

    fn clipboard_count(&self) -> BoxFuture<'_, i64> {
        Box::pin(async { 1 })
    }

    fn clipboard_text(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async { Some("secret".into()) })
    }

    fn set_clipboard(&self, _text: String) -> BoxFuture<'_, Option<i64>> {
        Box::pin(async { Some(1) })
    }

    fn names(&self) -> (String, String) {
        ("mac".into(), String::new())
    }

    fn input(&self, display: String, input: Value) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.note(format!("input {display} {input}"));
            Ok(())
        })
    }

    fn release_input(&self) {
        self.note("release".into());
    }

    fn confirm(&self, _who: String) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
}

async fn until(what: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !what() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("in time");
}

#[tokio::test]
async fn the_network_process_gets_the_screen_and_nothing_else() {
    let screen = Arc::new(Screen::default());
    let (root_end, net_end) = tokio::io::duplex(64 * 1024);
    let (from_net, to_net) = tokio::io::split(root_end);
    let (mut from_root, mut to_root) = tokio::io::split(net_end);
    let (port, mut queue) = RemoteScreenPort::new(("mac".into(), String::new()), [false; 6], true, true);
    tokio::spawn(serve_screen(
        Arc::clone(&screen) as Arc<dyn ScreenPort>,
        from_net,
        writer(to_net),
        |_| {},
    ));
    tokio::spawn(async move {
        while let Some(message) = queue.recv().await {
            write_message(&mut to_root, &message, &[]).await.unwrap();
        }
    });
    let receiving = Arc::clone(&port);
    tokio::spawn(async move {
        while let Some((message, body)) = read_from_root(&mut from_root).await {
            receiving.receive(message, body);
        }
    });

    assert_eq!(port.displays().await, vec![json!({ "id": "1" })]);
    assert_eq!(port.capture("1".into(), 100_000).await.unwrap().width, 8192, "the root process clamps");
    port.input("1".into(), json!({ "type": "text" })).await.unwrap();
    assert!(screen.log.lock().unwrap().contains(&r#"input 1 {"type":"text"}"#.to_string()));
    assert_eq!(port.clipboard_text().await, None, "the clipboard does not cross");

    let (sink, mut frames) = tokio::sync::watch::channel(None);
    let stream = port.stream("1".into(), 1600, 1_000, sink).await.unwrap();
    frames.wait_for(Option::is_some).await.unwrap();
    assert_eq!(frames.borrow().as_ref().unwrap().jpeg, vec![1, 2]);
    assert!(screen.log.lock().unwrap().contains(&"stream 1600 60".to_string()));
    drop(stream);
    until(|| screen.streams.load(Ordering::SeqCst) == 0).await;

    let (sink, mut videos) = mpsc::unbounded_channel();
    let options = VideoOptions { max_width: 1920, fps: 30, bitrate_kbps: u32::MAX, show_pointer: true };
    let video = port.video("1".into(), options, sink).await.unwrap();
    let frame = videos.recv().await.unwrap();
    assert_eq!((frame.data, frame.description.unwrap().to_vec(), frame.key), (vec![3, 4, 5], vec![9, 9], true));
    video.control.request_key_frame();
    video.control.set_bitrate(1);
    until(|| screen.log.lock().unwrap().contains(&"bitrate 100".to_string())).await;
    drop(video);
    assert!(videos.recv().await.is_none(), "the sink goes with the stream");

    let awake = port.keep_display_on();
    until(|| screen.streams.load(Ordering::SeqCst) == 1).await;
    drop(awake);
    until(|| screen.streams.load(Ordering::SeqCst) == 0).await;

    port.close();
    assert!(port.input("1".into(), json!({})).await.is_err());
}

#[tokio::test]
async fn a_message_that_is_too_big_or_unknown_ends_the_connection() {
    let frame = |header: &[u8], length: u32, body: u32| {
        let mut bytes = length.to_be_bytes().to_vec();
        bytes.extend(body.to_be_bytes());
        bytes.extend(header);
        bytes
    };
    for bytes in [
        frame(b"", u32::MAX, 0),
        frame(br#""Release""#, 9, 1),
        frame(br#""Shell""#, 7, 0),
    ] {
        let screen = Arc::new(Screen::default());
        let (to_net, _queue) = mpsc::channel(1);
        serve_screen(Arc::clone(&screen) as Arc<dyn ScreenPort>, bytes.as_slice(), to_net, |_| {}).await;
        assert_eq!(*screen.log.lock().unwrap(), vec!["release".to_string()], "all keys are let go");
    }
}
