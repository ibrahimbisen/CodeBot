//! Config writes of the ACP facade: the model and effort of a thread (`AcpConfiguration.applyConfig`),
//! the session settings of a turn, and `setSessionSetting`. Ported from `src/backend/acp-configuration.ts`
//! and `#applyTurnSettings` / `readSessionSettings` / `setSessionSetting` of `src/backend/acp-client.ts`.
//! `unlisted` models (`additionalModels`) set their own session config before the model.
//! Conformance: `tests/acp_session.rs` scenarios `settings-*` against the TS client's wire.

use super::*;
use crate::acp_config::{
    effort_wire_value, is_effort_option_pub, listed_effort_pub, select_values_pub, session_settings_snapshot,
};
use crate::acp_flavor::{config_conflict, config_set_unsaved, model_set_unsaved};
use crate::rpc::RpcError;

const CONFIG_CONFLICT_RETRIES: usize = 2;
const CONFIG_CONFLICT_RETRY: Duration = Duration::from_millis(250);

/// `AcpConfiguration` state shared by all threads of one agent process.
#[derive(Default)]
pub(super) struct SharedConfig {
    /// The model set process wide and confirmed (`#processModel`).
    process_model: Option<String>,
    in_flight: usize,
    overlapped: bool,
    timed_out: bool,
    /// `session/set_config_option` is unknown to the agent for the model (`#modelConfigMissing`).
    model_config_missing: bool,
}

fn is_method_not_found(error: &ClientError) -> bool {
    request_error(error).is_some_and(|e| e.code == -32601)
}

fn str_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `withCurrentValue`.
fn with_current_value(options: &[Value], config_id: &str, value: &Value) -> Vec<Value> {
    options
        .iter()
        .map(|option| {
            if str_of(option, "id") != Some(config_id) {
                return option.clone();
            }
            let boolean = str_of(option, "type") == Some("boolean");
            if (boolean && value.is_boolean()) || (!boolean && value.is_string()) {
                let mut changed = option.clone();
                changed["currentValue"] = value.clone();
                changed
            } else {
                option.clone()
            }
        })
        .collect()
}

impl AcpFacade {
    fn config_categories(&self) -> Vec<String> {
        self.categories()
    }

    /// `#timed` + `#setConfigOption`: one `session/set_config_option` with the conflict retries of the flavor
    /// and the settings timeout text; a write the agent could not save is taken as done (`configSetUnsaved`).
    async fn set_config_option(&self, thread: &Arc<Mutex<Thread>>, session: &str, config_id: &str, value: &Value) -> Result<Vec<Value>, ClientError> {
        let mut params = json!({"sessionId": session, "configId": config_id, "value": value});
        if value.is_boolean() {
            params["type"] = json!("boolean");
        }
        match self.timed("session/set_config_option", params).await {
            Ok(response) => Ok(crate::acp_config::answer_config_options(&response)),
            Err(error) => match request_error(&error) {
                Some(request) if config_set_unsaved(self.inner.flavor, &request) => {
                    let options = thread.lock().unwrap().config_options.clone();
                    Ok(with_current_value(&options, config_id, value))
                }
                _ => Err(error),
            },
        }
    }

    async fn timed(&self, method: &str, params: Value) -> Result<Value, ClientError> {
        let mut attempts = 0;
        loop {
            match self.inner.client.request(method, params.clone()).await {
                Ok(response) => return Ok(response),
                Err(error) => {
                    let conflict = request_error(&error).is_some_and(|e| config_conflict(self.inner.flavor, &FlavorError::Request(&e)));
                    if conflict && attempts < CONFIG_CONFLICT_RETRIES {
                        attempts += 1;
                        tokio::time::sleep(CONFIG_CONFLICT_RETRY).await;
                        continue;
                    }
                    if conflict {
                        return Err(ClientError::SettingsConflict(text::with_provider(text::SETTINGS_CONFLICT, &self.inner.label)));
                    }
                    if matches!(&error, ClientError::Rpc(RpcError::Timeout { .. })) {
                        return Err(message_error(text::with_provider(text::SETTINGS_TIMED_OUT, &self.inner.label)));
                    }
                    return Err(error);
                }
            }
        }
    }

    /// `#setModel`: `session/set_model`; a model the agent changed but could not save is accepted (`modelSetUnsaved`).
    async fn set_model(&self, session: &str, model: &str) -> Result<(), ClientError> {
        self.inner.config.lock().unwrap().process_model = None;
        match self.timed("session/set_model", json!({"sessionId": session, "modelId": model})).await {
            Ok(_) => Ok(()),
            Err(error) => match request_error(&error) {
                Some(request) if model_set_unsaved(self.inner.flavor, &request) => Ok(()),
                _ => Err(error),
            },
        }
    }

    /// `AcpConfiguration.applyConfig`: write the wanted model, then the wanted effort, into the session.
    pub(super) async fn apply_config(
        &self,
        thread: &Arc<Mutex<Thread>>,
        session: &str,
        model: Option<&str>,
        effort: Option<&str>,
        require_model: bool,
    ) -> Result<(), ClientError> {
        let categories = self.config_categories();
        let refs: Vec<&str> = categories.iter().map(String::as_str).collect();
        let models = self.models();
        for (category, value) in [("model", model), ("thought_level", effort)] {
            let Some(value) = value.filter(|v| !v.is_empty()) else { continue };
            let current = thread.lock().unwrap().current_model.clone();
            if category == "thought_level"
                && let Some(current_id) = &current
                && let Some(current_model) = models.iter().find(|m| &m.id == current_id)
                && let Some(uses) = current_model.uses_model_reasoning_effort
            {
                let listed = listed_effort_pub(value, |level| current_model.supported_reasoning_efforts.iter().any(|e| e == level));
                if uses && let Some(listed) = listed {
                    let wire = current_model.reasoning_effort_wire_values.iter().find(|(k, _)| *k == listed).map(|(_, v)| v.clone()).unwrap_or(listed);
                    self.timed(
                        "session/set_model",
                        json!({"sessionId": session, "modelId": current_id, "_meta": {"reasoningEffort": wire}}),
                    )
                    .await?;
                }
                continue;
            }
            let unlisted = if category == "model" {
                self.inner.options.additional_models.as_ref().and_then(|models| models.unlisted(value))
            } else {
                None
            };
            if category == "model" && unlisted.is_none() {
                let overrides = std::mem::take(&mut thread.lock().unwrap().unlisted_overrides);
                for (config_id, original) in overrides {
                    let response = self
                        .timed("session/set_config_option", json!({"sessionId": session, "configId": config_id, "value": original}))
                        .await?;
                    thread.lock().unwrap().config_options = crate::acp_config::answer_config_options(&response);
                }
            }
            let config_options = thread.lock().unwrap().config_options.clone();
            let options: Vec<&Value> = config_options
                .iter()
                .filter(|candidate| {
                    if category == "thought_level" {
                        is_effort_option_pub(candidate, &refs)
                    } else {
                        str_of(candidate, "category") == Some("model") && str_of(candidate, "type") == Some("select")
                    }
                })
                .collect();
            let option = (category == "model")
                .then(|| options.iter().copied().find(|candidate| select_values_pub(candidate).contains(&value)))
                .flatten()
                .or_else(|| unlisted.as_ref().and_then(|_| options.iter().copied().find(|candidate| str_of(candidate, "id") == Some("model"))))
                .or_else(|| options.first().copied());
            let model_config_id = (category == "model").then(|| flavor_value(self.inner.flavor, "modelConfigId")).and_then(|v| v.as_str().map(str::to_string));
            if let Some(config_id_default) = model_config_id {
                let config_id = option.and_then(|o| str_of(o, "id")).unwrap_or(&config_id_default).to_string();
                let held = option.and_then(|o| o.get("currentValue")).and_then(Value::as_str).map(str::to_string).or_else(|| current.clone());
                if held.as_deref() != Some(value) {
                    let missing = self.inner.config.lock().unwrap().model_config_missing;
                    let response = if missing {
                        None
                    } else {
                        match self.set_config_option(thread, session, &config_id, &json!(value)).await {
                            Ok(options) => Some(options),
                            Err(error) if option.is_none() && is_method_not_found(&error) => None,
                            Err(error) => return Err(error),
                        }
                    };
                    match response {
                        Some(options) => thread.lock().unwrap().config_options = options,
                        None => {
                            self.inner.config.lock().unwrap().model_config_missing = true;
                            self.set_model(session, value).await?;
                        }
                    }
                }
                thread.lock().unwrap().current_model = Some(value.to_string());
                continue;
            }
            let Some(option) = option else {
                if category == "model" && current.as_deref() != Some(value) {
                    self.set_model(session, value).await?;
                    thread.lock().unwrap().current_model = Some(value.to_string());
                }
                continue;
            };
            let option_id = str_of(option, "id").unwrap_or("").to_string();
            let option_current = option.get("currentValue").cloned();
            let values: Vec<String> = select_values_pub(option).into_iter().map(str::to_string).collect();
            let wanted = if category == "thought_level" { effort_wire_value(&values, value) } else { Some(value.to_string()) };
            let listed = wanted.as_ref().is_some_and(|w| values.contains(w));
            let selected = if listed {
                wanted
            } else if unlisted.is_some() && option_id == "model" {
                Some(value.to_string())
            } else {
                None
            };
            let Some(selected) = selected else {
                if category == "model"
                    && require_model
                    && !values.iter().any(|candidate| {
                        value.strip_prefix(&format!("{candidate}-")).is_some_and(crate::acp_config::is_reasoning_effort_pub)
                    })
                {
                    let name = models.iter().find(|m| m.id == value).map(|m| m.name.clone()).unwrap_or_else(|| value.to_string());
                    let message = text::MODEL_NOT_OFFERED.replace("{provider}", &self.inner.label).replace("{model}", &name);
                    return Err(ClientError::ModelNotOffered(message));
                }
                continue;
            };
            let sets_on_change = flavor_flag(self.inner.flavor, "setsConfigOnlyOnChange") == json!(true);
            if sets_on_change
                && listed
                && option_current.as_ref().and_then(Value::as_str) == Some(selected.as_str())
                && !thread.lock().unwrap().unconfirmed.contains(&option_id)
            {
                if category == "model" {
                    thread.lock().unwrap().current_model = Some(selected);
                }
                continue;
            }
            for (config_id, config_value) in if listed { Vec::new() } else { unlisted.clone().unwrap_or_default() } {
                let required = thread.lock().unwrap().config_options.iter().find(|candidate| str_of(candidate, "id") == Some(config_id.as_str())).cloned();
                let Some(required) = required.filter(|required| str_of(required, "type") == Some("select")) else { continue };
                if str_of(&required, "currentValue") == Some(config_value.as_str()) {
                    continue;
                }
                {
                    let mut guard = thread.lock().unwrap();
                    if !guard.unlisted_overrides.iter().any(|(known, _)| *known == config_id) {
                        guard.unlisted_overrides.push((config_id.clone(), required.get("currentValue").cloned().unwrap_or(Value::Null)));
                    }
                }
                let response = self
                    .timed("session/set_config_option", json!({"sessionId": session, "configId": config_id, "value": config_value}))
                    .await?;
                thread.lock().unwrap().config_options = crate::acp_config::answer_config_options(&response);
            }
            let process_wide = category == "model" && flavor_flag(self.inner.flavor, "processWideModel") == json!(true);
            if process_wide {
                let mut shared = self.inner.config.lock().unwrap();
                if shared.process_model.as_deref() == Some(selected.as_str()) {
                    drop(shared);
                    let mut guard = thread.lock().unwrap();
                    guard.current_model = Some(selected.clone());
                    guard.config_options = with_current_value(&guard.config_options, &option_id, &json!(selected));
                    continue;
                }
                shared.process_model = None;
                if shared.in_flight > 0 {
                    shared.overlapped = true;
                }
                shared.in_flight += 1;
            }
            let outcome = self.set_config_option(thread, session, &option_id, &json!(selected)).await;
            if process_wide {
                let mut shared = self.inner.config.lock().unwrap();
                match &outcome {
                    Ok(_) if !shared.overlapped && !shared.timed_out => shared.process_model = Some(selected.clone()),
                    Err(error) if error.to_string().contains("did not answer in time") => shared.timed_out = true,
                    _ => {}
                }
                shared.in_flight -= 1;
                if shared.in_flight == 0 {
                    shared.overlapped = false;
                }
            } else if sets_on_change {
                let mut guard = thread.lock().unwrap();
                if outcome.is_ok() {
                    guard.unconfirmed.remove(&option_id);
                } else {
                    guard.unconfirmed.insert(option_id.clone());
                }
            }
            let options = outcome?;
            let mut guard = thread.lock().unwrap();
            guard.config_options = options;
            if category == "model" {
                guard.current_model = Some(selected);
            }
        }
        Ok(())
    }

    /// `#applyTurnSettings`.
    pub(super) async fn apply_turn_settings(
        &self,
        thread: &Arc<Mutex<Thread>>,
        session: &str,
        params: &TurnParams,
        require_model: bool,
    ) -> Result<(), ClientError> {
        self.apply_config(thread, session, params.model.as_deref(), params.effort.as_deref(), require_model).await?;
        for (config_id, value) in params.session_settings.iter().flatten() {
            if !value.is_boolean() && !value.is_string() {
                return Err(message_error(text::SETTING_INVALID));
            }
            let snapshot = self.settings_snapshot(thread);
            let option = snapshot["options"].as_array().and_then(|options| options.iter().find(|o| str_of(o, "id") == Some(config_id)).cloned());
            let available = match &option {
                Some(option) if str_of(option, "type") == Some("boolean") => value.is_boolean(),
                Some(option) => {
                    value.as_str().is_some_and(|v| option["options"].as_array().is_some_and(|choices| choices.iter().any(|c| str_of(c, "value") == Some(v))))
                }
                None => false,
            };
            if available && option.as_ref().and_then(|o| o.get("currentValue")) != Some(value) {
                self.set_setting(thread, session, config_id, value).await?;
            }
        }
        Ok(())
    }

    pub(super) fn settings_snapshot(&self, thread: &Arc<Mutex<Thread>>) -> Value {
        let categories = self.config_categories();
        let refs: Vec<&str> = categories.iter().map(String::as_str).collect();
        session_settings_snapshot(&thread.lock().unwrap().config_options, &refs)
    }

    /// `AcpConfiguration.set`.
    async fn set_setting(&self, thread: &Arc<Mutex<Thread>>, session: &str, config_id: &str, value: &Value) -> Result<Value, ClientError> {
        let snapshot = self.settings_snapshot(thread);
        let Some(option) = snapshot["options"].as_array().and_then(|options| options.iter().find(|o| str_of(o, "id") == Some(config_id)).cloned()) else {
            return Err(message_error(text::SETTING_UNAVAILABLE));
        };
        let invalid = if str_of(&option, "type") == Some("boolean") {
            !value.is_boolean()
        } else {
            !value.as_str().is_some_and(|v| option["options"].as_array().is_some_and(|choices| choices.iter().any(|c| str_of(c, "value") == Some(v))))
        };
        if invalid {
            return Err(message_error(text::SETTING_INVALID));
        }
        let options = self.set_config_option(thread, session, config_id, value).await?;
        thread.lock().unwrap().config_options = options;
        Ok(self.settings_snapshot(thread))
    }

    /// `readSessionSettings`.
    pub fn session_settings_read(&self, thread_id: &str) -> Result<Value, ClientError> {
        let thread = self.thread(thread_id).ok_or_else(|| message_error(format!("Unknown ACP session: {thread_id}")))?;
        Ok(self.settings_snapshot(&thread))
    }

    /// `setSessionSetting`: write one setting of an idle thread and tell the app.
    pub async fn session_setting_set(&self, thread_id: &str, config_id: &str, value: &Value) -> Result<Value, ClientError> {
        let thread = self.thread(thread_id).ok_or_else(|| message_error(format!("Unknown ACP session: {thread_id}")))?;
        {
            let guard = thread.lock().unwrap();
            if guard.mapper.is_some() || guard.opening {
                return Err(message_error(text::SETTINGS_BUSY));
            }
        }
        let snapshot = self.set_setting(&thread, thread_id, config_id, value).await?;
        let mut params = snapshot.clone();
        params["threadId"] = json!(thread_id);
        // TS puts the thread id first: `{ threadId, ...snapshot }`.
        let mut ordered = serde_json::Map::new();
        ordered.insert("threadId".into(), json!(thread_id));
        if let Some(map) = snapshot.as_object() {
            ordered.extend(map.clone());
        }
        self.emit(FacadeEvent::Notification(Notification { method: "codebot/sessionSettings/updated".into(), params: Value::Object(ordered) }));
        Ok(snapshot)
    }
}
