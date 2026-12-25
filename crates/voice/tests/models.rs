//! The model downloads (`VoiceModelService`) against a local HTTP server: the status events, the file checks, the
//! failures and their texts, cancel, shutdown and removal.
mod common;

use codebot_voice::contract::ModelFile;
use codebot_voice::models::{ModelService, ModelStatus, Phase, StatusListener, UrlRewrite};
use codebot_voice::text::text;
use common::{Reply, Server, sha256};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Fixture {
    server: Server,
    service: Arc<ModelService>,
    events: Arc<Mutex<Vec<ModelStatus>>>,
    folder: tempfile::TempDir,
}

fn file(name: &str, body: &[u8]) -> ModelFile {
    ModelFile { name: name.to_owned(), url: format!("https://models.test/{name}"), bytes: body.len() as u64, sha256: sha256(body) }
}

async fn fixture(files: Vec<ModelFile>, retired: Vec<String>) -> Fixture {
    let server = Server::start().await;
    let folder = tempfile::tempdir().unwrap();
    let events: Arc<Mutex<Vec<ModelStatus>>> = Arc::default();
    let sink = Arc::clone(&events);
    let listener: StatusListener = Arc::new(move |status: &ModelStatus| sink.lock().unwrap().push(status.clone()));
    let base = server.address.clone();
    let rewrite: UrlRewrite = Arc::new(move |url: &str| url.replace("https://models.test", &base));
    let service =
        ModelService::with_files("whisper-turbo", folder.path().join("model"), files, retired, listener, Some(rewrite));
    Fixture { server, service, events, folder }
}

fn phases(events: &[ModelStatus]) -> Vec<(Phase, Option<u32>)> {
    events.iter().map(|status| (status.phase, status.progress)).collect()
}

#[tokio::test]
async fn a_missing_model_downloads_with_progress_and_becomes_ready() {
    let first = vec![7u8; 300_000];
    let second = vec![9u8; 100_000];
    let fixture = fixture(vec![file("a.onnx", &first), file("b.txt", &second)], vec![]).await;
    fixture.server.reply("/a.onnx", Reply { chunk: 50_000, ..Reply::ok(first.clone()) });
    fixture.server.reply("/b.txt", Reply::ok(second.clone()));
    let status = fixture.service.get_status().await.unwrap();
    assert_eq!((status.phase, status.progress, status.message.clone()), (Phase::Missing, None, None));
    assert_eq!(phases(&fixture.events.lock().unwrap()), vec![(Phase::Missing, None)]);
    fixture.events.lock().unwrap().clear();
    let status = fixture.service.prepare().await.unwrap();
    assert_eq!((status.phase, status.progress), (Phase::Ready, Some(100)));
    let events = phases(&fixture.events.lock().unwrap());
    assert_eq!(events.first(), Some(&(Phase::Downloading, Some(0))));
    assert_eq!(events.last(), Some(&(Phase::Ready, Some(100))));
    let progress: Vec<u32> = events.iter().filter(|(phase, _)| *phase == Phase::Downloading).filter_map(|(_, p)| *p).collect();
    assert!(progress.windows(2).all(|pair| pair[0] < pair[1]), "progress only goes up and never repeats: {progress:?}");
    let model = fixture.folder.path().join("model");
    assert_eq!(std::fs::read(model.join("a.onnx")).unwrap(), first);
    assert_eq!(std::fs::read(model.join("b.txt")).unwrap(), second);
    assert!(!model.join("a.onnx.part").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&model).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(model.join("a.onnx")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    fixture.events.lock().unwrap().clear();
    let requests = fixture.server.requests.lock().unwrap().len();
    let again = fixture.service.prepare().await.unwrap();
    assert_eq!(again.phase, Phase::Ready);
    assert_eq!(fixture.server.requests.lock().unwrap().len(), requests, "a complete model downloads nothing");
    assert!(fixture.events.lock().unwrap().is_empty(), "a ready model sends no event");
}

#[tokio::test]
async fn download_failures_end_in_the_download_failed_status() {
    let body = vec![1u8; 10_000];
    for reply in [
        Reply::status(404),
        Reply::ok(vec![2u8; 10_000]),
        Reply::ok(vec![1u8; 9_999]),
        Reply { headers: vec![("Content-Length".into(), "10001".into())], ..Reply::ok(vec![1u8; 10_001]) },
    ] {
        let fixture = fixture(vec![file("a.onnx", &body)], vec![]).await;
        fixture.server.reply("/a.onnx", reply);
        let status = fixture.service.prepare().await.unwrap();
        assert_eq!(status.phase, Phase::Error);
        assert_eq!(status.message.as_deref(), Some(text("error.voice.downloadFailed").as_str()));
        let model = fixture.folder.path().join("model");
        assert!(!model.join("a.onnx").exists());
        assert!(!model.join("a.onnx.part").exists());
    }
}

#[tokio::test]
async fn cancel_and_shutdown_stop_a_running_download() {
    let body = vec![3u8; 1_000_000];
    let fixture = fixture(vec![file("a.onnx", &body)], vec![]).await;
    fixture.server.reply("/a.onnx", Reply { chunk: 10_000, hang_after: Some(100_000), ..Reply::ok(body.clone()) });
    let service = Arc::clone(&fixture.service);
    let running = tokio::spawn(async move { service.prepare().await });
    wait_for(|| fixture.events.lock().unwrap().iter().any(|status| status.progress.is_some_and(|p| p >= 5))).await;
    let cancelled = fixture.service.cancel().await.unwrap();
    assert_eq!((cancelled.phase, cancelled.message.clone()), (Phase::Missing, None));
    assert_eq!(running.await.unwrap().unwrap().phase, Phase::Missing);
    assert!(!fixture.folder.path().join("model/a.onnx.part").exists());

    let stopped = fixture_with_hang(&body).await;
    let service = Arc::clone(&stopped.service);
    let running = tokio::spawn(async move { service.prepare().await });
    wait_for(|| stopped.events.lock().unwrap().iter().any(|status| status.progress.is_some_and(|p| p >= 5))).await;
    stopped.service.shutdown().await;
    let status = running.await.unwrap().unwrap();
    assert_eq!(status.phase, Phase::Error);
    assert_eq!(status.message.as_deref(), Some(text("error.voice.downloadStopped").as_str()));
    let after = stopped.service.prepare().await.unwrap();
    assert_eq!(after.message.as_deref(), Some(text("error.voice.downloadStopped").as_str()));
}

async fn fixture_with_hang(body: &[u8]) -> Fixture {
    let fixture = fixture(vec![file("a.onnx", body)], vec![]).await;
    fixture.server.reply("/a.onnx", Reply { chunk: 10_000, hang_after: Some(100_000), ..Reply::ok(body.to_vec()) });
    fixture
}

#[tokio::test]
async fn remove_deletes_the_folder_and_retired_files_go_once_the_model_is_complete() {
    let body = b"model".to_vec();
    let fixture = fixture(vec![file("a.onnx", &body)], vec!["old.onnx".into()]).await;
    fixture.server.reply("/a.onnx", Reply::ok(body.clone()));
    let model = fixture.folder.path().join("model");
    std::fs::create_dir_all(&model).unwrap();
    std::fs::write(model.join("old.onnx"), b"old").unwrap();
    fixture.service.remove_retired_files().await.unwrap();
    assert!(model.join("old.onnx").exists(), "an incomplete model keeps its old files");
    fixture.service.prepare().await.unwrap();
    assert!(!model.join("old.onnx").exists(), "a finished download removes the old files");
    std::fs::write(model.join("old.onnx"), b"old").unwrap();
    fixture.service.remove_retired_files().await.unwrap();
    assert!(!model.join("old.onnx").exists());
    let ended = Arc::new(Mutex::new(false));
    let flag = Arc::clone(&ended);
    let status = fixture.service.remove(Box::pin(async move { *flag.lock().unwrap() = true })).await.unwrap();
    assert_eq!((status.phase, status.progress), (Phase::Missing, None));
    assert!(*ended.lock().unwrap(), "the host that uses the files ends first");
    assert!(!model.exists());
}

#[tokio::test]
async fn a_changed_file_is_checked_again() {
    let body = b"model".to_vec();
    let fixture = fixture(vec![file("a.onnx", &body)], vec![]).await;
    fixture.server.reply("/a.onnx", Reply::ok(body.clone()));
    assert_eq!(fixture.service.prepare().await.unwrap().phase, Phase::Ready);
    let changed = fixture.folder.path().join("model/a.onnx");
    std::fs::write(&changed, b"MODEL").unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&changed).unwrap().set_modified(later).unwrap();
    assert_eq!(fixture.service.get_status().await.unwrap().phase, Phase::Missing);
}

async fn wait_for(mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out");
}
