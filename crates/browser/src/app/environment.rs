use super::agent::AgentToolCall;
use super::pane::{Geometry, clamp_geometry};
use super::text::{AppError, AppResult};
use super::{BrowserApp, State, inputs, lock};
use serde_json::{Value, json};

const MAX_SIDE: f64 = 16_384.0;
const MAX_PIXELS: f64 = 8_388_608.0;
const RECORDING_LIMIT_MS: u64 = 300_000;
const RECORDING_LIMIT_BYTES: u64 = 104_857_600;

fn preset_size(preset: Option<&str>) -> Option<(f64, f64, f64)> {
    match preset {
        Some("desktop") => Some((1_440.0, 900.0, 1.0)),
        Some("tablet") => Some((820.0, 1_180.0, 2.0)),
        Some("mobile") => Some((390.0, 844.0, 3.0)),
        _ => None,
    }
}

fn number(value: f64) -> Value {
    if value.fract() == 0.0 { json!(value as i64) } else { json!(value) }
}

fn resolve(args: &Value, current: &Value, panel: (f64, f64)) -> Result<Value, String> {
    let given = |key: &str| args.get(key).filter(|value| !value.is_null());
    let amount = |key: &str| given(key).and_then(Value::as_f64);
    let preset = given("preset").and_then(Value::as_str);
    let viewport = &current["viewport"];
    let now = |key: &str| viewport[key].as_f64().unwrap_or(1.0);
    let size = preset_size(preset);
    let own_scale = amount("deviceScaleFactor");
    let fills_now = viewport["mode"] == "fill";
    let from_panel = preset == Some("fill") || (own_scale.is_some() && preset.is_none() && fills_now);
    let width = amount("width").or(size.map(|size| size.0)).unwrap_or(if from_panel { panel.0 } else { now("width") }).round();
    let height = amount("height").or(size.map(|size| size.1)).unwrap_or(if from_panel { panel.1 } else { now("height") }).round();
    let fill = if preset == Some("fill") && own_scale.is_none() {
        true
    } else {
        fills_now && preset.is_none() && own_scale.is_none() && amount("width").is_none() && amount("height").is_none()
    };
    let (least_width, least_height) = if fill { (1.0, 1.0) } else { (320.0, 240.0) };
    if !(least_width..=MAX_SIDE).contains(&width) || !(least_height..=MAX_SIDE).contains(&height) {
        return Err("Viewport dimensions are outside the supported range.".into());
    }
    let scale = if fill { 1.0 } else { own_scale.or(size.map(|size| size.2)).unwrap_or_else(|| now("deviceScaleFactor")) };
    if !(0.5..=4.0).contains(&scale) {
        return Err("deviceScaleFactor must be between 0.5 and 4.".into());
    }
    if width * height * scale * scale > MAX_PIXELS {
        return Err("The physical viewport must not exceed 8,388,608 pixels.".into());
    }
    let kept_preset = match preset {
        Some("desktop" | "tablet" | "mobile") => json!(preset),
        Some(_) => Value::Null,
        None => viewport["preset"].clone(),
    };
    Ok(json!({
        "viewport": {
            "mode": if fill { "fill" } else { "custom" },
            "width": number(width),
            "height": number(height),
            "deviceScaleFactor": number(scale),
            "preset": kept_preset,
        },
        "colorScheme": given("colorScheme").unwrap_or(&current["colorScheme"]),
        "reducedMotion": given("reducedMotion").unwrap_or(&current["reducedMotion"]),
    }))
}

pub(super) fn own_size(environment: &Value) -> Option<Geometry> {
    let viewport = environment.get("viewport").filter(|viewport| viewport["mode"] == "custom")?;
    let side = |key: &str| viewport[key].as_f64();
    Some(Geometry { width: side("width")?, height: side("height")?, scale: side("deviceScaleFactor")? })
}

fn plain(environment: &Value) -> bool {
    own_size(environment).is_none() && environment["colorScheme"] == "system" && environment["reducedMotion"] != json!(true)
}

impl BrowserApp {
    fn panel_size(&self, s: &State) -> Option<Geometry> {
        let bounds = s.bounds.map(inputs::validate_bounds)?;
        let window = self.shell.view_window(s.target)?;
        Some(clamp_geometry(Geometry { width: bounds.width * window.zoom, height: bounds.height * window.zoom, scale: window.scale }))
    }

    async fn size_page(&self, host_id: &str, size: Option<Geometry>) -> AppResult<()> {
        match size {
            Some(size) => {
                let params = json!({ "tabId": host_id, "width": number(size.width), "height": number(size.height), "scale": number(size.scale) });
                self.host_call("viewport", params).await?;
            }
            None => {
                self.host_call("viewportClear", json!({ "tabId": host_id })).await?;
            }
        }
        Ok(())
    }

    async fn page_media(&self, host_id: &str, environment: &Value) -> AppResult<()> {
        let params = json!({ "tabId": host_id, "colorScheme": environment["colorScheme"], "reducedMotion": environment["reducedMotion"] });
        self.host_call("media", params).await.map(|_| ())
    }

    pub(super) async fn apply_environment(&self, tab_id: &str, host_id: &str) {
        let environment = lock(&self.state).tab(tab_id).map(|tab| tab.environment.clone()).filter(|environment| !plain(environment));
        let Some(environment) = environment else { return };
        let applied = async {
            if let Some(size) = own_size(&environment) {
                self.size_page(host_id, Some(size)).await?;
            }
            self.page_media(host_id, &environment).await
        };
        if let Err(error) = applied.await {
            self.shell.log("browser environment", &error.message);
        }
    }

    pub(super) async fn agent_set_environment(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<Value> {
        let work = self.enqueue_tool(tab_id, |host_id| async move {
            let (environment, panel) = {
                let s = lock(&self.state);
                let tab = s.tab(tab_id).ok_or_else(|| super::unknown_tab(tab_id))?;
                let panel = self.panel_size(&s);
                let size = panel.map_or((1_200.0, 800.0), |panel| (panel.width, panel.height));
                (resolve(&call.args, &tab.environment, size).map_err(AppError::new)?, panel)
            };
            self.size_page(&host_id, own_size(&environment).or(panel)).await?;
            self.page_media(&host_id, &environment).await?;
            if let Some(tab) = lock(&self.state).tab_mut(tab_id) {
                tab.environment = environment;
            }
            self.apply_view();
            self.persist().await?;
            self.emit_changed();
            self.read_page(call, tab_id, &host_id, None).await.map(|read| read.snapshot)
        });
        self.unless_dialog(call, tab_id, work).await
    }

    pub(super) async fn agent_recording_start(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<Value> {
        let work = self.enqueue_tool(tab_id, |host_id| async move {
            self.require_no_secret_document(tab_id, "Recording")?;
            let viewport = lock(&self.state).tab(tab_id).map(|tab| tab.environment["viewport"].clone()).unwrap_or_default();
            let params = json!({
                "tabId": host_id,
                "viewportMode": viewport["mode"],
                "width": viewport["width"],
                "height": viewport["height"],
                "scale": viewport["deviceScaleFactor"],
            });
            self.host_call("recordingStart", params).await
        });
        self.unless_dialog(call, tab_id, work).await?;
        Ok(json!({ "recording": true, "tabId": tab_id, "limits": { "durationMs": RECORDING_LIMIT_MS, "bytes": RECORDING_LIMIT_BYTES } }))
    }

    pub(super) async fn agent_recording_stop(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<Value> {
        let work = self.enqueue_tool(tab_id, |host_id| async move { self.host_call("recordingStop", json!({ "tabId": host_id })).await });
        Ok(json!({ "artifact": self.unless_dialog(call, tab_id, work).await? }))
    }

    pub(super) fn drop_recording(&self, tab_id: &str) {
        let host_id = lock(&self.state).tab(tab_id).filter(|tab| tab.recording).and_then(|tab| tab.host_id.clone());
        let Some(host_id) = host_id else { return };
        let me = self.me.clone();
        self.rt.spawn(async move {
            if let Some(app) = me.upgrade() {
                app.discard_recording(&host_id).await;
            }
        });
    }

    pub(super) async fn discard_recording(&self, host_id: &str) {
        let active = self.host_call("recordingActive", json!({ "tabId": host_id })).await;
        if !active.is_ok_and(|answer| answer["recording"] == json!(true)) {
            return;
        }
        let stopped = self.host_call("recordingStop", json!({ "tabId": host_id, "discard": true })).await;
        if let Some(path) = stopped.ok().and_then(|artifact| artifact["path"].as_str().map(str::to_string)) {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::default_environment;
    use super::*;

    const PANEL: (f64, f64) = (1_000.0, 700.0);

    fn viewport(args: Value, current: &Value) -> Value {
        resolve(&args, current, PANEL).unwrap()["viewport"].take()
    }

    #[test]
    fn a_preset_gives_the_size_of_its_device() {
        let start = default_environment();
        let mobile = resolve(&json!({ "preset": "mobile", "colorScheme": "dark" }), &start, PANEL).unwrap();
        assert_eq!(mobile["viewport"], json!({ "mode": "custom", "width": 390, "height": 844, "deviceScaleFactor": 3, "preset": "mobile" }));
        assert_eq!((mobile["colorScheme"].as_str(), mobile["reducedMotion"].as_bool()), (Some("dark"), Some(false)));
        assert_eq!(own_size(&mobile), Some(Geometry { width: 390.0, height: 844.0, scale: 3.0 }));
        let turned = viewport(json!({ "width": 844, "height": 390 }), &mobile);
        assert_eq!(turned, json!({ "mode": "custom", "width": 844, "height": 390, "deviceScaleFactor": 3, "preset": "mobile" }));
        let back = viewport(json!({ "preset": "fill" }), &mobile);
        assert_eq!(back, json!({ "mode": "fill", "width": 1000, "height": 700, "deviceScaleFactor": 1, "preset": null }));
    }

    #[test]
    fn a_scale_alone_makes_the_panel_size_fixed_and_a_color_alone_keeps_the_size() {
        let start = default_environment();
        assert_eq!(viewport(json!({ "deviceScaleFactor": 1.5 }), &start), json!({ "mode": "custom", "width": 1000, "height": 700, "deviceScaleFactor": 1.5, "preset": null }));
        assert_eq!(viewport(json!({ "colorScheme": "light" }), &start), start["viewport"]);
        assert!(plain(&start));
        assert!(!plain(&resolve(&json!({ "reducedMotion": true }), &start, PANEL).unwrap()));
    }

    #[test]
    fn sizes_out_of_range_are_refused() {
        let start = default_environment();
        let refused = |args: Value| resolve(&args, &start, PANEL).unwrap_err();
        assert!(refused(json!({ "width": 200, "height": 500 })).contains("supported range"));
        assert!(refused(json!({ "width": 500, "height": 500, "deviceScaleFactor": 5 })).contains("between 0.5 and 4"));
        assert!(refused(json!({ "width": 4000, "height": 4000 })).contains("8,388,608"));
    }
}
