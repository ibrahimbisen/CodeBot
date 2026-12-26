//! The end of a chat's process: TS `#closeRuntime`, `#endFailedQuery`, `#requeueUnreadSteers`, `releaseThread` and the
//! background work that an unexpected end takes with it (`lostBackgroundWork`).
use super::texts::source_text;
use super::stopped_work::{self, LostTask};
use super::{BackgroundTask, Emitter, Inner, Runtime, State, codebot_tools, turn};
use codebot_runtime::redaction::redact_text;
use serde_json::json;

pub(crate) enum End {
    Closed,
    Failed(String),
}

/// TS `LostBackgroundWork`, with the run of the process that had it.
#[derive(Debug, Clone)]
pub(crate) struct LostWork {
    serial: u64,
    pub tasks: Vec<BackgroundTask>,
    pub origins: Vec<Option<String>>,
}

fn lost_work(rt: &Runtime) -> Option<LostWork> {
    if rt.active_turn.is_some() || !rt.config.persist_session || rt.config.profile_generation {
        return None;
    }
    let tasks = stopped_work::running(rt);
    if tasks.is_empty() {
        return None;
    }
    let started = tasks.iter().filter_map(|task| rt.task_turns.get(&task.id).cloned().flatten()).map(Some);
    let origins = rt.ended_task_turns.iter().cloned().chain(started).collect();
    Some(LostWork { serial: rt.serial, tasks, origins })
}

fn lost_task_line(lost: &LostTask) -> String {
    let task = &lost.task;
    let id = &task.id;
    let label = if task.description.is_empty() { id } else { &task.description };
    match task.kind.as_str() {
        "local_agent" => match &lost.old_transcript {
            None => format!("- Subagent \"{label}\": resume it with SendMessage to '{id}'."),
            Some(file) => format!(
                "- Subagent \"{label}\" ({id}): it cannot be resumed here. Its record is in {}; give that file to a new subagent.",
                file.display()
            ),
        },
        "local_bash" => format!("- Background command \"{label}\" (task {id})."),
        _ => format!("- Background task \"{label}\" (task {id})."),
    }
}

/// TS `lostBackgroundWorkNote(tasks)`.
pub(crate) fn lost_work_note(tasks: &[LostTask]) -> String {
    let mut lines = vec![
        "<codebot_lost_background_work>".to_string(),
        "CodeBot note, not a message from the user. The Claude Code process that ran your background work ended (it stopped by itself, or CodeBot started another one, for example for another account or new settings). This background work stopped, or it ended but its result did not reach you, and it does not report back on its own:".to_string(),
    ];
    lines.extend(tasks.iter().map(lost_task_line));
    lines.push("CodeBot shows the user a line that names this work. Resume or restart only the work that the user's request still needs, and wait for its result. A step possibly finished before the stop: check its result before you do it again. This note does not approve a risky action.".to_string());
    lines.push("Write each line for the user in the language of the user's chat messages, not in the language of CodeBot notes or other agents.".to_string());
    lines.push("</codebot_lost_background_work>".to_string());
    lines.join("\n")
}

/// The line in the chat about work that stopped.
pub(crate) fn tell_user(em: &Emitter, thread_id: &str, agent_id: Option<&str>, turn_id: &str, tasks: &[LostTask]) {
    let names: Vec<&str> = tasks
        .iter()
        .map(|lost| if lost.task.description.is_empty() { lost.task.id.as_str() } else { lost.task.description.as_str() })
        .collect();
    let message = source_text("status.provider.claudeBackgroundWorkStopped", &[("names", names.join(", "))]);
    em.notify("warning", json!({"threadId": thread_id, "agentId": agent_id, "turnId": turn_id, "message": message}));
}

/// `#claimsLostWork(runtime)`: the lost work of an older process of the chat goes.
fn claims_lost_work(state: &mut State, thread_id: &str, serial: u64) -> bool {
    let claims = state.lost_work.get(thread_id).is_some_and(|lost| lost.serial == serial);
    if !claims {
        state.lost_work.remove(thread_id);
    }
    claims
}

fn requeue_unread_steers(em: &Emitter, rt: &mut Runtime) {
    let mut by_turn: Vec<(String, Vec<String>)> = Vec::new();
    for (_, delivery, turn) in rt.unread_steers.drain(..) {
        match by_turn.iter_mut().find(|(known, _)| *known == turn) {
            Some((_, deliveries)) => deliveries.push(delivery),
            None => by_turn.push((turn, vec![delivery])),
        }
    }
    for (turn, deliveries) in by_turn {
        em.notify("codebot/unread-steers", json!({"threadId": rt.id, "turnId": turn, "unreadSteers": deliveries}));
    }
}

fn end_turn(inner: &Inner, state: &mut State, thread_id: &str, end: End) {
    let Some(rt) = state.threads.get_mut(thread_id) else { return };
    let Some(stalled) = rt.active_turn.as_ref().map(|turn| turn.stalled) else { return };
    turn::end_tool_calls(&inner.emitter, rt);
    let (status, error) = match end {
        End::Failed(error) => ("failed", Some(error)),
        End::Closed if stalled => ("failed", Some(source_text("error.agent.turnStalled", &[("provider", "Claude".into())]))),
        End::Closed => ("interrupted", None),
    };
    turn::complete_turn(inner, state, thread_id, status, error, true);
}

/// Why the app ends the process of a chat or takes its end, and the background work that goes with it. No name, path or
/// text of the chat.
pub(crate) fn log_end(rt: &Runtime, why: &str) {
    let tasks = stopped_work::running(rt);
    let subagents = tasks.iter().filter(|task| task.kind == "local_agent").count();
    let other_tasks = tasks.len() - subagents;
    let thread_id = rt.id.as_str();
    let during_turn = rt.active_turn.is_some();
    if tasks.is_empty() {
        tracing::info!(thread_id, why, subagents, other_tasks, during_turn, "A Claude process of a chat ends.");
    } else {
        tracing::warn!(thread_id, why, subagents, other_tasks, during_turn, "A Claude process with background work ends.");
    }
}

/// Ends the process of a chat, and tells the app what ends with it. With `keep` the next message opens the session again.
pub(crate) fn close_runtime(inner: &Inner, state: &mut State, thread_id: &str, end: End, keep: bool, why: &str) {
    let Some(rt) = state.threads.get_mut(thread_id) else { return };
    log_end(rt, why);
    stopped_work::record(&inner.config_directory(), rt);
    rt.query.close();
    let serial = rt.serial;
    let stopped = rt.active_turn.as_ref().is_some_and(|turn| turn.stop_requested);
    let works = rt.background_tasks > 0 || rt.awaits_result_turn;
    rt.background_tasks = 0;
    rt.awaits_result_turn = false;
    codebot_tools::cancel_thread(inner, thread_id);
    turn::stop_background_cards(&inner.emitter, state, thread_id);
    if works {
        let mut params = json!({"threadId": thread_id, "running": false, "closed": true});
        if claims_lost_work(state, thread_id, serial) {
            params["lost"] = json!(true);
        }
        inner.emitter.notify("codebot/background-work", params);
    }
    end_turn(inner, state, thread_id, end);
    let Some(mut rt) = state.threads.remove(thread_id) else { return };
    if !stopped {
        requeue_unread_steers(&inner.emitter, &mut rt);
    }
    if keep && state.running && rt.config.persist_session {
        state.released.insert(thread_id.to_string(), rt.pending_config.unwrap_or(rt.config));
    }
}

/// `#endFailedQuery(runtime, error)`. Only a Claude that cannot run at all takes the provider down; else the other chats go
/// on, and the next message opens this one again.
pub(crate) fn end_failed_query(inner: &Inner, state: &mut State, thread_id: &str, error: String) {
    let Some(rt) = state.threads.get(thread_id) else { return };
    if !rt.answered && !turn::sandbox_unavailable(&error) && turn::provider_unusable(&error) {
        turn::complete_turn(inner, state, thread_id, "failed", Some(error.clone()), false);
        if state.running {
            state.running = false;
            inner.emitter.exit(error);
        }
        return;
    }
    tracing::warn!(thread_id, error = %redact_text(&error), "A Claude query failed.");
    if let Some(lost) = lost_work(rt) {
        state.lost_work.insert(thread_id.to_string(), lost);
    }
    // The text of an ended process has its exit code or signal; its error output is in the line above, redacted.
    let why = redact_text(error.split(". stderr:").next().unwrap_or_default());
    close_runtime(inner, state, thread_id, End::Failed(error), true, &why);
}

/// `releaseThread(threadId, resumes)`: the process of the chat ends. The app opens the session again with `resumes`; else the
/// chat has another session or is gone, and nothing of it stays.
pub(crate) fn release_thread(inner: &Inner, state: &mut State, thread_id: &str, resumes: bool) {
    state.released.remove(thread_id);
    state.lost_work.remove(thread_id);
    close_runtime(inner, state, thread_id, End::Closed, false, "released by the app");
    if !resumes {
        state.turn_context.forget(thread_id);
        state.taken_prompts.remove(thread_id);
        state.subagent_cards.remove(thread_id);
        state.processes.remove(thread_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_note_names_each_task_that_stopped() {
        let task = |id: &str, kind: &str, description: &str| LostTask {
            task: BackgroundTask { id: id.into(), kind: kind.into(), description: description.into() },
            old_transcript: None,
        };
        let note = lost_work_note(&[
            task("a1", "local_agent", "Read the logs"),
            task("b1", "local_bash", "Watch the log"),
            task("c1", "remote", ""),
        ]);
        let lines: Vec<&str> = note.lines().collect();
        assert_eq!(lines[0], "<codebot_lost_background_work>");
        assert_eq!(lines[2], "- Subagent \"Read the logs\": resume it with SendMessage to 'a1'.");
        assert_eq!(lines[3], "- Background command \"Watch the log\" (task b1).");
        assert_eq!(lines[4], "- Background task \"c1\" (task c1).");
        assert_eq!(lines.last(), Some(&"</codebot_lost_background_work>"));
    }
}
