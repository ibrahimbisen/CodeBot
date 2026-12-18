//! Conformance of the version adapters: every case recorded by `tests/ts/record-*.ts` runs through the Rust port and
//! the exact JSON text must equal the TypeScript text (compared as SHA-256), errors compare the message.
mod common;

use codebot_team::js::stringify;
use codebot_team::v1_http::{self, Profile, V4_BASE, V5_BASE, V6_BASE, V7_BASE, V8_BASE};
use codebot_team::v1_adapter;
use common::{replay_adapter, AdapterSample};
use serde_json::Value;

fn text(result: Result<Value, codebot_team::error::ProtocolError>) -> Result<String, String> {
    result.map(|v| stringify(&v)).map_err(|e| e.0)
}

fn flat(result: Result<String, codebot_team::error::ProtocolError>) -> Result<String, String> {
    result.map_err(|e| e.0)
}

#[test]
fn v1_http_and_current_adapter() {
    let count = replay_adapter("adapter-v1.json", |name, s: &AdapterSample, input: &Value| match name {
        "v1.req" => text(v1_http::decode_request(&s.method, &s.path, input)),
        "v1.res" => text(v1_http::decode_response(&s.method, &s.path, s.status, input)),
        "cur.decReq" => text(v1_adapter::decode_request(&s.method, &s.path, input)),
        "cur.decRes" => text(v1_adapter::decode_response(&s.method, &s.path, s.status, input)),
        "cur.encReq" => flat(v1_adapter::encode_request(&s.method, &s.path, input, false)),
        "cur.encReqP" => flat(v1_adapter::encode_request(&s.method, &s.path, input, true)),
        "cur.encRes" => flat(v1_adapter::encode_response(&s.method, &s.path, s.status, input, false)),
        "cur.encResP" => flat(v1_adapter::encode_response(&s.method, &s.path, s.status, input, true)),
        other => panic!("unknown function {other}"),
    });
    assert!(count > 30_000, "{count}");
}

#[test]
fn provider_aware_base_codecs_v4_to_v8() {
    let profiles: [(&str, &Profile); 5] = [("v4", &V4_BASE), ("v5", &V5_BASE), ("v6", &V6_BASE), ("v7", &V7_BASE), ("v8", &V8_BASE)];
    let count = replay_adapter("adapter-base.json", |name, s: &AdapterSample, input: &Value| {
        let (version, function) = name.split_once('.').unwrap();
        let profile = profiles.iter().find(|(v, _)| *v == version).unwrap().1;
        match function {
            "req" => text(v1_http::decode_request_with(profile, &s.method, &s.path, input)),
            "res" => text(v1_http::decode_response_with(profile, &s.method, &s.path, s.status, input)),
            "decReq" => text(v1_adapter::decode_request_current(profile, &s.method, &s.path, input)),
            "decRes" => text(v1_adapter::decode_response_current(profile, &s.method, &s.path, s.status, input)),
            "encReq" => flat(v1_adapter::encode_request_with(profile, &s.method, &s.path, input, false)),
            "encRes" => flat(v1_adapter::encode_response_with(profile, &s.method, &s.path, s.status, input, false)),
            other => panic!("unknown function {other}"),
        }
    });
    assert!(count > 40_000, "{count}");
}

#[test]
fn conversation_codec_routes() {
    let count = replay_adapter("adapter-conversation.json", |name, s: &AdapterSample, input: &Value| {
        assert_eq!(name, "route");
        let codec = codebot_team::wire::route_codec(&s.path).unwrap_or_else(|| panic!("{}: no codec", s.path));
        if s.kind == "req" {
            text(codec.decode_request(input))
        } else {
            text(codec.decode_response(s.status, input))
        }
    });
    assert!(count > 6_000, "{count}");
}

#[test]
fn v2_webrtc_http_adapter() {
    use codebot_team::v2_adapter;
    let count = replay_adapter("adapter-v2.json", |name, s: &AdapterSample, input: &Value| match name {
        "v2.encReq" => text(v2_adapter::encode_request(&s.method, &s.path, input, false)),
        "v2.encReqP" => text(v2_adapter::encode_request(&s.method, &s.path, input, true)),
        "v2.decReq" => text(v2_adapter::decode_request(&s.method, &s.path, input, false)),
        "v2.decReqP" => text(v2_adapter::decode_request(&s.method, &s.path, input, true)),
        "v2.encRes" => text(v2_adapter::encode_response(&s.method, &s.path, s.status, input, false)),
        "v2.encResP" => text(v2_adapter::encode_response(&s.method, &s.path, s.status, input, true)),
        "v2.decRes" => text(v2_adapter::decode_response(&s.method, &s.path, s.status, input)),
        other => panic!("unknown function {other}"),
    });
    assert!(count > 15_000, "{count}");
}

#[test]
fn feature_adapters_v4_to_v8() {
    use codebot_team::v4_adapter::{Adapter, RequestOptions, ResponseOptions, V4, V5, V6, V7, V8};
    let adapters: [(&str, Adapter, &str); 5] =
        [("v4", V4, "adapter-v4.json"), ("v5", V5, "adapter-v5.json"), ("v6", V6, "adapter-v6.json"), ("v7", V7, "adapter-v7.json"), ("v8", V8, "adapter-v8.json")];
    let mut total = 0;
    for (version, adapter, file) in adapters {
        total += replay_adapter(file, |name, s: &AdapterSample, input: &Value| {
            let (_, function) = name.split_once('.').unwrap();
            let request = |preserve, model| RequestOptions { preserve_semantic_tags: preserve, agent_create_model: model };
            let response = |preserve| ResponseOptions { preserve_semantic_tags: preserve, ..Default::default() };
            let all = ResponseOptions {
                history_extent: true,
                ui_blocks: true,
                subagents: true,
                prompt_multi_select: true,
                video_generation: true,
                usage_tertiary: true,
                usage_groups: true,
                usage_read_failed: true,
                agent_pending_runtime: true,
                memory_changes: true,
                ..Default::default()
            };
            assert!(name.starts_with(version), "{name}");
            match function {
                "encReq" => flat(adapter.encode_request(&s.method, &s.path, input, &request(false, false))),
                "encReqP" => flat(adapter.encode_request(&s.method, &s.path, input, &request(true, false))),
                "encReqM" => flat(adapter.encode_request(&s.method, &s.path, input, &request(false, true))),
                "decReq" => text(adapter.decode_request(&s.method, &s.path, input, &request(false, false))),
                "decReqP" => text(adapter.decode_request(&s.method, &s.path, input, &request(true, false))),
                "decReqM" => text(adapter.decode_request(&s.method, &s.path, input, &request(false, true))),
                "encRes" => flat(adapter.encode_response(&s.method, &s.path, s.status, input, &response(false))),
                "encResP" => flat(adapter.encode_response(&s.method, &s.path, s.status, input, &response(true))),
                "encResX" => flat(adapter.encode_response(&s.method, &s.path, s.status, input, &all)),
                "encResH" => flat(adapter.encode_response(&s.method, &s.path, s.status, input, &ResponseOptions { history_extent: true, subagents: true, ..Default::default() })),
                "encResQ" => flat(adapter.encode_response(&s.method, &s.path, s.status, input, &ResponseOptions { queue_hold: true, ..Default::default() })),
                "encResS" => flat(adapter.encode_response(
                    &s.method,
                    &s.path,
                    s.status,
                    input,
                    &ResponseOptions { queue_hold: true, queue_hold_sign_in: true, usage_groups: true, ..Default::default() },
                )),
                "decRes" => text(adapter.decode_response(&s.method, &s.path, s.status, input)),
                other => panic!("unknown function {other}"),
            }
        });
    }
    assert!(total > 30_000, "{total}");
}

#[test]
fn v3_adapter() {
    use codebot_team::v4_adapter::{RequestOptions, ResponseOptions, V3};
    let count = replay_adapter("adapter-v3.json", |name, s: &AdapterSample, input: &Value| {
        let request = |preserve| RequestOptions { preserve_semantic_tags: preserve, agent_create_model: false };
        let response = |preserve| ResponseOptions { preserve_semantic_tags: preserve, ..Default::default() };
        match name {
            "v3.encReq" => flat(V3.encode_request(&s.method, &s.path, input, &request(false))),
            "v3.encReqP" => flat(V3.encode_request(&s.method, &s.path, input, &request(true))),
            "v3.decReq" => text(V3.decode_request(&s.method, &s.path, input, &request(false))),
            "v3.decReqP" => text(V3.decode_request(&s.method, &s.path, input, &request(true))),
            "v3.encRes" => flat(V3.encode_response(&s.method, &s.path, s.status, input, &response(false))),
            "v3.encResP" => flat(V3.encode_response(&s.method, &s.path, s.status, input, &response(true))),
            "v3.decRes" => text(V3.decode_response(&s.method, &s.path, s.status, input)),
            other => panic!("unknown function {other}"),
        }
    });
    assert!(count > 6_000, "{count}");
}

#[test]
fn webrtc_adapters_and_http_codecs() {
    use codebot_team::v4_adapter::{Adapter, RequestOptions, ResponseOptions, V4, V5, V6, V7, V8};
    use codebot_team::webrtc_adapter as w;
    let all = ResponseOptions {
        history_extent: true,
        ui_blocks: true,
        subagents: true,
        prompt_multi_select: true,
        video_generation: true,
        usage_tertiary: true,
        usage_groups: true,
        usage_read_failed: true,
        agent_pending_runtime: true,
        memory_changes: true,
        queue_hold: true,
        queue_hold_sign_in: true,
        ..Default::default()
    };
    let adapters: [(&str, Adapter); 5] = [("w4", V4), ("w5", V5), ("w6", V6), ("w7", V7), ("w8", V8)];
    let request = |preserve, model| RequestOptions { preserve_semantic_tags: preserve, agent_create_model: model };
    let count = replay_adapter("adapter-webrtc.json", |name, s: &AdapterSample, input: &Value| {
        let (version, function) = name.split_once('.').unwrap();
        let none = ResponseOptions::default();
        let jtext = |r: Result<Value, codebot_team::error::ProtocolError>| text(r);
        if let Some((_, adapter)) = adapters.iter().find(|(v, _)| *v == version) {
            return match function {
                "encReq" => jtext(adapter.webrtc_encode_request(&s.method, &s.path, input, &request(false, false))),
                "decReq" => jtext(adapter.webrtc_decode_request(&s.method, &s.path, input, &request(false, false))),
                "encRes" => jtext(adapter.webrtc_encode_response(&s.method, &s.path, s.status, input, &none)),
                "decRes" => jtext(adapter.webrtc_decode_response(&s.method, &s.path, s.status, input)),
                "encReqM" => jtext(adapter.webrtc_encode_request(&s.method, &s.path, input, &request(true, true))),
                "decReqM" => jtext(adapter.webrtc_decode_request(&s.method, &s.path, input, &request(false, true))),
                "encResX" => jtext(adapter.webrtc_encode_response(&s.method, &s.path, s.status, input, &all)),
                other => panic!("unknown function {version}.{other}"),
            };
        }
        match (version, function) {
            ("w3", "encReq") => text(w::v3_encode_request(&s.method, &s.path, input, false)),
            ("w3", "encReqP") => text(w::v3_encode_request(&s.method, &s.path, input, true)),
            ("w3", "decReq") => text(w::v3_decode_request(&s.method, &s.path, input, false)),
            ("w3", "decReqP") => text(w::v3_decode_request(&s.method, &s.path, input, true)),
            ("w3", "encRes") => text(w::v3_encode_response(&s.method, &s.path, s.status, input, false)),
            ("w3", "encResP") => text(w::v3_encode_response(&s.method, &s.path, s.status, input, true)),
            ("w3", "decRes") => text(w::v3_decode_response(&s.method, &s.path, s.status, input)),
            ("w9", "encReq") => text(w::v9_webrtc_encode_request(&s.method, &s.path, input, &request(false, false))),
            ("w9", "encReqM") => text(w::v9_webrtc_encode_request(&s.method, &s.path, input, &request(false, true))),
            ("w9", "decReq") => text(w::v9_webrtc_decode_request(&s.method, &s.path, input, &request(false, false))),
            ("w9", "decRes") => text(w::v9_webrtc_decode_response(&s.method, &s.path, s.status, input)),
            ("w10", "decRes") => text(w::v10_webrtc_decode_response(&s.method, &s.path, s.status, input)),
            (h, function) if h.starts_with('h') => {
                let codec = w::team_http_codec(h[1..].parse().ok());
                let with = |options: ResponseOptions| w::HttpCodecOptions { agent_create_model: true, response: options };
                match function {
                    "encReq" => flat(codec.encode_request(&s.method, &s.path, input, &with(none))),
                    "decReq" => text(codec.decode_request(&s.method, &s.path, input, &with(ResponseOptions { preserve_semantic_tags: true, ..none }))),
                    "encRes" => {
                        let options = if h[1..].parse::<u8>().unwrap() >= 7 && h != "h1" { all } else { none };
                        flat(codec.encode_response(&s.method, &s.path, s.status, input, &with(options)))
                    }
                    "decRes" => text(codec.decode_response(&s.method, &s.path, s.status, input)),
                    other => panic!("unknown function {h}.{other}"),
                }
            }
            _ => panic!("unknown function {name}"),
        }
    });
    assert!(count > 6_000, "{count}");
}

#[test]
fn side_routes() {
    use codebot_team::side::{team_side_route_codec, SideOptions};
    let all = SideOptions {
        history_extent: true,
        channel_attention: true,
        agent_task_ui_blocks: true,
        channel_isolation: true,
        channel_picture: true,
        channel_browser: true,
        channel_seen_subtasks: true,
        channel_task_waits: true,
        mcp_many_servers: true,
        provider_many_accounts: true,
        provider_account_usage_details: true,
        routine_results_whatsapp: true,
        storage_workflow_files: true,
        group_chat: true,
    };
    let only = |flag: &str| {
        let mut options = SideOptions::default();
        match flag {
            "historyExtent" => options.history_extent = true,
            "channelAttention" => options.channel_attention = true,
            "agentTaskUiBlocks" => options.agent_task_ui_blocks = true,
            "channelIsolation" => options.channel_isolation = true,
            "channelPicture" => options.channel_picture = true,
            "channelBrowser" => options.channel_browser = true,
            "channelSeenSubtasks" => options.channel_seen_subtasks = true,
            "channelTaskWaits" => options.channel_task_waits = true,
            "mcpManyServers" => options.mcp_many_servers = true,
            "providerManyAccounts" => options.provider_many_accounts = true,
            "providerAccountUsageDetails" => options.provider_account_usage_details = true,
            "routineResultsWhatsApp" => options.routine_results_whatsapp = true,
            "storageWorkflowFiles" => options.storage_workflow_files = true,
            "groupChat" => options.group_chat = true,
            other => panic!("unknown flag {other}"),
        }
        options
    };
    let count = replay_adapter("adapter-side.json", |name, s: &AdapterSample, input: &Value| {
        let codec = team_side_route_codec(&s.path).unwrap_or_else(|| panic!("no side codec for {}", s.path));
        let parts: Vec<&str> = name.split('.').collect();
        let options = match parts[1] {
            "n" | "u" => SideOptions::default(),
            "a" => all,
            flag => only(flag),
        };
        if parts[2] == "req" {
            text(codec.request(&s.path, input, &options))
        } else {
            text(codec.response(&s.path, s.status, input, &options))
        }
    });
    assert!(count > 15_000, "{count}");
}

#[test]
fn optional_events() {
    use codebot_team::events::{optional_team_event, optional_team_event_to_current};
    let count = replay_adapter("adapter-events.json", |name, _s: &AdapterSample, input: &Value| {
        let run = |ui: bool| optional_team_event(input, ui).map_err(|e| e.0);
        let show = |event: Option<Value>| event.map_or_else(|| "null".to_string(), |v| stringify(&v));
        match name {
            "ev.opt" => run(false).map(show),
            "ev.optUi" => run(true).map(show),
            "ev.optCur" => run(false).map(|event| show(event.map(|e| optional_team_event_to_current(&e)))),
            other => panic!("unknown function {other}"),
        }
    });
    assert!(count > 4_000, "{count}");
}

#[test]
fn v1_and_provider_aware_events() {
    let profiles: [(&str, &Profile); 6] = [("v1", &v1_http::V1), ("v4", &V4_BASE), ("v5", &V5_BASE), ("v6", &V6_BASE), ("v7", &V7_BASE), ("v8", &V8_BASE)];
    let count = replay_adapter("adapter-events-base.json", |name, _s: &AdapterSample, input: &Value| {
        let (version, function) = name.split_once('.').unwrap();
        let profile = profiles.iter().find(|(v, _)| *v == version).unwrap().1;
        match function {
            "dec" => v1_http::events::decode_event_text(profile, input).map_err(|e| e.0),
            "enc" => v1_http::events::encode_event(profile, input)
                .map(|text| text.map_or_else(|| "null".to_string(), |t| stringify(&Value::String(t))))
                .map_err(|e| e.0),
            other => panic!("unknown function {other}"),
        }
    });
    assert!(count > 6_000, "{count}");
}

#[test]
fn current_event_encoders_v4_to_v8() {
    use codebot_team::event_adapter::{encode_current_event, EventOptions, Version};
    let versions: [(&str, Version, &Profile); 5] =
        [("v4", Version::V4, &V4_BASE), ("v5", Version::V5, &V5_BASE), ("v6", Version::V6, &V6_BASE), ("v7", Version::V7, &V7_BASE), ("v8", Version::V8, &V8_BASE)];
    let all = EventOptions {
        preserve_browser_secrets: true,
        browser_sign_in: true,
        browser_vault_skip: true,
        ui_blocks: true,
        subagents: true,
        prompt_multi_select: true,
        video_generation: true,
        context_usage: true,
        background_work: true,
        subagent_turns: true,
        usage_tertiary: true,
        usage_groups: true,
        usage_read_failed: true,
        agent_pending_runtime: true,
        memory_changes: true,
        queue_hold: true,
        queue_hold_sign_in: true,
        error_link: true,
        ..EventOptions::default()
    };
    let count = replay_adapter("adapter-events-current.json", |name, _s: &AdapterSample, input: &Value| {
        let (version, set) = name.split_once('.').unwrap();
        let (_, v, profile) = versions.iter().find(|(n, _, _)| *n == version).unwrap();
        let options = match set {
            "n" => EventOptions::default(),
            "tags" => EventOptions { preserve_semantic_tags: true, ..EventOptions::default() },
            "secrets" => EventOptions { preserve_browser_secrets: true, ..EventOptions::default() },
            "all" => all,
            "allNoSignIn" => EventOptions { queue_hold_sign_in: false, preserve_browser_secrets: false, ..all },
            other => panic!("unknown option set {other}"),
        };
        encode_current_event(*v, profile, input, &options)
            .map(|text| text.map_or_else(|| "null".to_string(), |t| stringify(&Value::String(t))))
            .map_err(|e| e.0)
    });
    assert!(count > 6_000, "{count}");
}

#[test]
fn current_event_decoders_and_webrtc_events() {
    use codebot_team::event_adapter::{
        create_event, create_v2_event, decode_current_event, decode_current_event_frame, decode_result_text, decode_v1_current_event, decode_v2_current_event_frame,
        EventOptions, Version,
    };
    let all = EventOptions {
        preserve_browser_secrets: true,
        browser_sign_in: true,
        browser_vault_skip: true,
        ui_blocks: true,
        subagents: true,
        prompt_multi_select: true,
        video_generation: true,
        context_usage: true,
        background_work: true,
        subagent_turns: true,
        usage_tertiary: true,
        usage_groups: true,
        usage_read_failed: true,
        agent_pending_runtime: true,
        memory_changes: true,
        queue_hold: true,
        queue_hold_sign_in: true,
        error_link: true,
        ..EventOptions::default()
    };
    let count = replay_adapter("adapter-events-decode.json", |name, s: &AdapterSample, input: &Value| {
        let version = match s.path.as_str() {
            "/event/v2" => None,
            "/event/v4" => Some(Version::V4),
            "/event/v5" => Some(Version::V5),
            "/event/v6" => Some(Version::V6),
            "/event/v7" => Some(Version::V7),
            "/event/v8" => Some(Version::V8),
            other => panic!("unknown path {other}"),
        };
        let sequence = Value::from(3);
        let frame = || serde_json::json!({ "version": 2, "type": "event", "sequence": 3, "payload": input });
        match (name, version) {
            ("dec", None) => decode_v1_current_event(input).map(|r| decode_result_text(&r)).map_err(|e| e.0),
            ("dec", Some(v)) => decode_current_event(v, input).map(|r| decode_result_text(&r)).map_err(|e| e.0),
            ("frame", None) => decode_v2_current_event_frame(&frame()).map(|v| stringify(&v)).map_err(|e| e.0),
            ("frame", Some(v)) => decode_current_event_frame(v, &frame()).map(|v| stringify(&v)).map_err(|e| e.0),
            ("create", None) => create_v2_event(&sequence, input, false).map(|v| stringify(&v)).map_err(|e| e.0),
            ("create", Some(v)) => create_event(v, &sequence, input, &EventOptions::default()).map(|v| stringify(&v)).map_err(|e| e.0),
            ("createAll", None) => create_v2_event(&sequence, input, true).map(|v| stringify(&v)).map_err(|e| e.0),
            ("createAll", Some(v)) => create_event(v, &sequence, input, &all).map(|v| stringify(&v)).map_err(|e| e.0),
            (other, _) => panic!("unknown function {other}"),
        }
    });
    assert!(count > 8_000, "{count}");
}

#[test]
fn the_subagent_count_crosses_only_with_its_option() {
    use codebot_team::event_adapter::{decode_current_event, decode_result_text, encode_current_event, EventOptions, Version};
    let event = serde_json::json!({ "type": "runtime-snapshot", "snapshot": {
        "agents": [], "activeTurns": [], "work": [], "latestMessages": [], "attentionComplete": true,
        "pendingPrompts": [], "pendingApprovals": [], "pendingBrowserTakeovers": [], "failedTurns": [],
        "subagentTurns": [{ "agentId": "agent-1", "turnId": "turn-1", "running": 5, "since": 1,
            "threads": [{ "threadId": "main-1", "running": 2 }, { "threadId": "side-1", "running": 3 }] }]
    } });
    let received = |options: &EventOptions| -> Value {
        let text = encode_current_event(Version::V8, &V8_BASE, &event, options).ok().flatten().expect("encoded");
        let decoded = decode_current_event(Version::V8, &serde_json::from_str(&text).unwrap()).ok().expect("decoded");
        serde_json::from_str(&decode_result_text(&decoded)).unwrap()
    };
    let with = received(&EventOptions { subagent_turns: true, ..EventOptions::default() });
    assert_eq!(with["event"]["snapshot"]["subagentTurns"], event["snapshot"]["subagentTurns"], "{with}");
    let without = received(&EventOptions::default());
    assert!(without["event"]["snapshot"].get("subagentTurns").is_none(), "{without}");
}
