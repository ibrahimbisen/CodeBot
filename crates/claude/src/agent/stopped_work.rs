//! Background work that ended with the process of a chat, until the agent hears of it. The list is kept for the whole
//! app, not for one client: a change of the account or of the provider program ends the client with its processes, and
//! the next turn of the agent runs on another one, often with a new session.
use super::options::ThreadConfig;
use super::{BackgroundTask, Runtime};
use crate::sessions::project_dir_name;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Debug, Clone)]
struct Stopped {
    agent_id: String,
    channel: bool,
    /// The session that ran the work, its folder and the Claude folder that has its transcripts.
    session: String,
    cwd: String,
    config_directory: PathBuf,
    tasks: Vec<BackgroundTask>,
}

static STOPPED: Mutex<Vec<Stopped>> = Mutex::new(Vec::new());

fn stopped() -> MutexGuard<'static, Vec<Stopped>> {
    STOPPED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The work of a process that the app is about to end.
pub(crate) fn running(rt: &Runtime) -> Vec<BackgroundTask> {
    let listed = |id: &str| rt.background_roster.iter().any(|task| task.id == id);
    let unreported = rt.unreported_tasks.iter().filter(|task| !listed(&task.id));
    rt.background_roster.iter().chain(unreported).cloned().collect()
}

pub(crate) fn record(config_directory: &Path, rt: &Runtime) {
    let tasks = running(rt);
    let Some(agent_id) = rt.config.agent_id.clone() else { return };
    if tasks.is_empty() || !rt.config.persist_session || rt.config.profile_generation {
        return;
    }
    stopped().push(Stopped {
        agent_id,
        channel: rt.config.channel_tools,
        session: rt.id.clone(),
        cwd: rt.config.cwd.clone(),
        config_directory: config_directory.to_path_buf(),
        tasks,
    });
}

/// A deleted agent hears nothing.
pub(crate) fn forget_agent(agent_id: &str) {
    stopped().retain(|lost| lost.agent_id != agent_id);
}

/// One task that stopped, and the old transcript of a subagent that the new session cannot resume.
pub(crate) struct LostTask {
    pub task: BackgroundTask,
    pub old_transcript: Option<PathBuf>,
}

fn old_transcript(lost: &Stopped, id: &str) -> Option<PathBuf> {
    let name = format!("agent-{id}.jsonl");
    let projects = fs::read_dir(lost.config_directory.join("projects")).ok()?;
    projects.flatten().map(|project| project.path().join(&lost.session).join("subagents").join(&name)).find(|file| file.is_file())
}

/// The CLI looks for the transcript of a subagent only in the folder of its own session, so the file goes there.
fn carry(transcript: &Path, lost: &Stopped, config_directory: &Path, cwd: &str, session: &str) -> std::io::Result<()> {
    let old_project = transcript.ancestors().nth(3).and_then(Path::file_name).map(|name| name.to_string_lossy().into_owned());
    let project = match old_project {
        Some(name) if lost.cwd == cwd => name,
        _ => project_dir_name(&fs::canonicalize(cwd)?.to_string_lossy()),
    };
    let folder = config_directory.join("projects").join(project).join(session).join("subagents");
    let target = folder.join(transcript.file_name().unwrap_or_default());
    if target == transcript || target.exists() {
        return Ok(());
    }
    fs::create_dir_all(&folder)?;
    let meta = transcript.with_extension("meta.json");
    if meta.is_file() {
        fs::copy(&meta, target.with_extension("meta.json"))?;
    }
    fs::copy(transcript, &target)?;
    Ok(())
}

/// The work of this agent that stopped, for the session `session` that goes on: the transcripts of its subagents are
/// copied to it, so that SendMessage resumes them.
pub(crate) fn take(config: &ThreadConfig, config_directory: &Path, session: &str) -> Vec<LostTask> {
    let Some(agent_id) = config.agent_id.as_deref().filter(|_| config.persist_session && !config.profile_generation) else {
        return Vec::new();
    };
    let taken: Vec<Stopped> = {
        let mut all = stopped();
        let (taken, kept) = std::mem::take(&mut *all)
            .into_iter()
            .partition(|lost| lost.agent_id == agent_id && lost.channel == config.channel_tools);
        *all = kept;
        taken
    };
    let mut tasks: Vec<LostTask> = Vec::new();
    for lost in &taken {
        for task in &lost.tasks {
            if tasks.iter().any(|known| known.task.id == task.id) {
                continue;
            }
            let mut old = None;
            if task.kind == "local_agent"
                && let Some(transcript) = old_transcript(lost, &task.id)
                && let Err(error) = carry(&transcript, lost, config_directory, &config.cwd, session)
            {
                tracing::warn!(%error, "A subagent transcript did not move to the new Claude session.");
                old = Some(transcript);
            }
            tasks.push(LostTask { task: task.clone(), old_transcript: old });
        }
    }
    tasks
}
