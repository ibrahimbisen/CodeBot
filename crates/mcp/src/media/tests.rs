//! Both services against a fake MCP server: sign-in, lists, price, upload, generation and download.
use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct Seen {
    calls: Mutex<Vec<(String, Value)>>,
    uploads: Mutex<Vec<(String, usize)>>,
    tokens: Mutex<Vec<String>>,
}

#[derive(Clone)]
struct Fake(Arc<Seen>);

fn answer(status: u16, content_type: &str, body: Vec<u8>, url: &str) -> FetchResponse {
    FetchResponse::from_parts(status, vec![("content-type".into(), content_type.into())], body, url)
}

fn tool(name: &str, arguments: &Value) -> Value {
    let params = &arguments["params"];
    match name {
        "list_workspaces" => json!({ "selectedWorkspaceId": null }),
        "list_projects" => json!({ "projects": [] }),
        "create_project" => json!({ "project_id": "p1" }),
        "get_upload_url" => json!({ "upload_url": "https://upload.sunra.ai/put", "asset_url": "https://cdn.sunra.ai/in.png" }),
        "create_image" | "create_video" => json!({ "task_id": "t1" }),
        "get_job" => json!({ "task_status": "COMPLETED", "out_image": "https://cdn.sunra.ai/out.png" }),
        "get_balance" => json!({ "availableBalance": 12.7 }),
        "estimate_cost" => json!({ "cost": { "total_credits": 3 } }),
        "list_models" => json!({ "models": [{ "model_id": "nano", "type": "image", "name": "Nano", "supported_aspect_ratios": ["1:1", "16:9"], "capabilities": ["image-editing"] }] }),
        "balance" => json!({ "credits": 40 }),
        "models_explore" => json!({ "items": if arguments["type"] == "video" {
            json!([{ "id": "kling4_0", "output_type": "video", "name": "Kling", "aspect_ratios": ["16:9"], "durations": [5, 10],
                "medias": [{ "roles": ["start_image", "end_image", "image_references"], "description": "" }],
                "parameters": [{ "name": "mode", "options": ["text-to-video", "image-to-video", "reference-to-video"] }, { "name": "sound", "type": "boolean", "default": true }] }])
        } else { json!([]) } }),
        "media_upload" => json!({ "uploads": [{ "upload_url": "https://upload.higgsfield.ai/put", "media_id": "m1" }] }),
        "media_confirm" => json!({ "results": [{ "media_id": "m1" }] }),
        "generate_video" if params["get_cost"] == true => json!({ "cost": { "credits": 9 } }),
        "generate_video" if params["prompt"] == "broke" => json!({ "error": "Not enough credits", "upgrade_url": "https://higgsfield.ai/plans" }),
        "generate_video" => json!({ "results": [{ "id": "j1", "status": "queued" }] }),
        "job_status" => json!({ "generation": { "status": "completed", "results": { "rawUrl": "https://d8j0ntlcm91z4.cloudfront.net/out.mp4" } } }),
        _ => json!({}),
    }
}

impl crate::fetch::Fetch for Fake {
    fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, Failure>> {
        Box::pin(async move {
            let url = request.url.clone();
            if request.method == "PUT" {
                self.0.uploads.lock().unwrap().push((url.clone(), request.body.as_ref().map_or(0, Vec::len)));
                return Ok(answer(200, "text/plain", Vec::new(), &url));
            }
            if !url.ends_with("/mcp") {
                let kind = if url.ends_with(".mp4") { "video/mp4" } else { "image/png" };
                return Ok(answer(200, kind, b"made".to_vec(), &url));
            }
            if request.method != "POST" {
                return Ok(answer(405, "text/plain", Vec::new(), &url));
            }
            let token = request.header("authorization").unwrap_or_default().to_owned();
            if token == "Bearer old" {
                return Ok(answer(401, "text/plain", Vec::new(), &url));
            }
            self.0.tokens.lock().unwrap().push(token);
            let message: Value = serde_json::from_slice(request.body.as_deref().unwrap_or_default()).unwrap();
            let result = match message["method"].as_str().unwrap_or_default() {
                "initialize" => json!({ "protocolVersion": "2025-06-18", "capabilities": { "tools": {} }, "serverInfo": { "name": "fake", "version": "1" } }),
                "tools/call" => {
                    let name = message["params"]["name"].as_str().unwrap().to_owned();
                    let arguments = message["params"]["arguments"].clone();
                    self.0.calls.lock().unwrap().push((name.clone(), arguments.clone()));
                    json!({ "content": [{ "type": "text", "text": tool(&name, &arguments).to_string() }] })
                }
                _ => return Ok(answer(202, "text/plain", Vec::new(), &url)),
            };
            let body = json!({ "jsonrpc": "2.0", "id": message["id"], "result": result });
            Ok(answer(200, "application/json", body.to_string().into_bytes(), &url))
        })
    }
}

fn sign_in(url: &str, token: &str, next: Option<&str>) -> SignIn {
    let (token, next) = (token.to_owned(), next.map(str::to_owned));
    SignIn {
        id: "a".into(),
        name: None,
        url: url.into(),
        token: Arc::new(move || {
            let token = token.clone();
            Box::pin(async move { Ok(Some(token)) })
        }),
        refresh: Arc::new(move |_| {
            let next = next.clone();
            Box::pin(async move { Ok(next) })
        }),
    }
}

fn catalog() -> (MediaCatalog, Arc<Seen>) {
    let seen = Arc::new(Seen::default());
    let fetch: SharedFetch = Arc::new(Fake(Arc::clone(&seen)));
    (MediaCatalog::new(Network { service: Arc::clone(&fetch), files: fetch }), seen)
}

const SUNRA: &str = "https://mcp.sunra.ai/mcp";
const HIGGSFIELD: &str = "https://mcp.higgsfield.ai/mcp";

fn specs() -> Value {
    json!({ "aspect": "16:9", "duration": 5, "resolution": null, "transparent": false, "options": [] })
}

#[tokio::test]
async fn sunra_lists_prices_and_makes_a_picture_from_an_input() {
    let (catalog, seen) = catalog();
    let sign_in = sign_in(SUNRA, "old", Some("new"));
    assert_eq!(catalog.credits(Service::Sunra, &sign_in).await, json!({ "available": 12, "quota": null }));
    let listed = catalog.models(Service::Sunra, &sign_in).await;
    assert_eq!((listed.models.len(), listed.fallback), (1, false));
    assert_eq!(listed.models[0]["id"], "sunra-nano");
    assert_eq!(catalog.price(Service::Sunra, &sign_in, false, "sunra-nano", "nano", &specs()).await, Some(3.0));
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("in.png");
    std::fs::write(&path, b"picture").unwrap();
    let request = MediaRequest {
        video: false,
        model: "nano".into(),
        catalog_id: "sunra-nano".into(),
        prompt: "A boat".into(),
        specs: specs(),
        files: vec![InputFile { role: "reference".into(), path: path.display().to_string(), mime_type: "image/png".into() }],
    };
    let made = catalog.generate(Service::Sunra, &sign_in, &request).await.unwrap();
    assert_eq!((made.bytes.as_slice(), made.mime_type.as_str(), made.extension.as_str()), (&b"made"[..], "image/png", "png"));
    assert_eq!(*seen.uploads.lock().unwrap(), vec![("https://upload.sunra.ai/put".to_owned(), 7)]);
    let calls = seen.calls.lock().unwrap();
    let create = &calls.iter().find(|(name, _)| name == "create_image").unwrap().1;
    assert_eq!(create["image_urls"], json!(["https://cdn.sunra.ai/in.png"]));
    assert_eq!((create["count"].as_u64(), create["auto_confirm"].as_bool()), (Some(1), Some(true)));
    assert!(seen.tokens.lock().unwrap().iter().all(|token| token == "Bearer new"));
}

#[tokio::test]
async fn higgsfield_makes_a_video_and_says_when_credits_are_missing() {
    let (catalog, seen) = catalog();
    let sign_in = sign_in(HIGGSFIELD, "t", None);
    assert_eq!(catalog.credits(Service::Higgsfield, &sign_in).await, json!({ "available": 40, "quota": null }));
    let listed = catalog.models(Service::Higgsfield, &sign_in).await;
    assert_eq!(listed.models[0]["id"], "higgsfield-kling4_0");
    assert_eq!(listed.models[0]["inputs"], json!(["frames", "references"]));
    assert_eq!(catalog.price(Service::Higgsfield, &sign_in, true, "higgsfield-kling4_0", "kling4_0", &specs()).await, Some(9.0));
    let mut request = MediaRequest {
        video: true,
        model: "kling4_0".into(),
        catalog_id: "higgsfield-kling4_0".into(),
        prompt: "A boat".into(),
        specs: specs(),
        files: Vec::new(),
    };
    let made = catalog.generate(Service::Higgsfield, &sign_in, &request).await.unwrap();
    assert_eq!(made.mime_type, "video/mp4");
    {
        let calls = seen.calls.lock().unwrap();
        let params = &calls.iter().rfind(|(name, _)| name == "generate_video").unwrap().1["params"];
        assert_eq!((params["mode"].as_str(), params["duration"].as_u64(), params["sound"].as_bool()), (Some("text-to-video"), Some(5), None));
    }
    request.prompt = "broke".into();
    let error = catalog.generate(Service::Higgsfield, &sign_in, &request).await.unwrap_err();
    assert_eq!(error.key, "error.workflow.higgsfieldNoCredits");
}

#[tokio::test]
async fn a_refused_sign_in_asks_to_sign_in_again() {
    let (catalog, _) = catalog();
    let sign_in = sign_in(SUNRA, "old", None);
    let request = MediaRequest { video: false, model: "nano".into(), catalog_id: "sunra-nano".into(), prompt: "x".into(), specs: specs(), files: Vec::new() };
    assert_eq!(catalog.generate(Service::Sunra, &sign_in, &request).await.unwrap_err().key, "error.workflow.sunraSignIn");
}
