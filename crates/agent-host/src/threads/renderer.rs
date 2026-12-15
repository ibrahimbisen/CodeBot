//! The renderer channels of the tasks (`agent:tasks:*`, the `local` side of `src/main/ipc/agent-handlers.ts`). A
//! channel keeps the renderer connection, decodes the payload as the TS parser does, and runs the work on the agent
//! thread. A failure is the error that the TS handler throws (`runCauseEffect` throws the original cause).
use crate::error::AgentResult;
use crate::host::AgentHost;
use crate::request::{agent_id, scoped_payload};
use crate::threads::{inputs, service};
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub const LIST: &str = "agent:tasks:list";
pub const LIST_ARCHIVED: &str = "agent:tasks:list-archived";
pub const READ: &str = "agent:tasks:read";
pub const READ_PAGE: &str = "agent:tasks:read-page";
pub const READ_AROUND: &str = "agent:tasks:read-around";
pub const START: &str = "agent:tasks:start";
pub const RUN_QUEUED_MESSAGE: &str = "agent:tasks:run-queued-message";
pub const BRANCH: &str = "agent:tasks:branch";
pub const STOP: &str = "agent:tasks:stop";
pub const CLOSE: &str = "agent:tasks:close";
pub const REOPEN: &str = "agent:tasks:reopen";
pub const RENAME: &str = "agent:tasks:rename";
pub const DELETE: &str = "agent:tasks:delete";
pub const READS: &str = "agent:tasks:reads";
pub const MARK_READ: &str = "agent:tasks:mark-read";
pub const COMPACT_CONTEXT: &str = "agent:tasks:compact-context";

pub const METHODS: &[&str] = &[
    LIST,
    LIST_ARCHIVED,
    READ,
    READ_PAGE,
    READ_AROUND,
    START,
    RUN_QUEUED_MESSAGE,
    BRANCH,
    STOP,
    CLOSE,
    REOPEN,
    RENAME,
    DELETE,
    READS,
    MARK_READ,
    COMPACT_CONTEXT,
];

/// The work of a channel on the agent thread.
type Work<T> = fn(Arc<AgentHost>, T) -> Pin<Box<dyn Future<Output = AgentResult<Value>>>>;

fn channel<T: Send + 'static>(
    registry: &mut Registry,
    host: &Arc<AgentHost>,
    method: &'static str,
    decode: fn(&Value) -> AgentResult<T>,
    work: Work<T>,
) {
    let host = Arc::clone(host);
    registry.register(method, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            let payload = scoped_payload(&call.params)?;
            let input = decode(&payload)?;
            let value = host.run(move |host| work(host, input)).await??;
            Ok(value)
        }
    });
}

fn done(result: AgentResult<()>) -> AgentResult<Value> {
    result.map(|()| Value::Null)
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    channel(registry, host, LIST, agent_id, |host, agent_id| {
        Box::pin(async move { service::list_tasks(&host, &agent_id) })
    });
    channel(registry, host, LIST_ARCHIVED, inputs::list_archived, |host, (agent_id, before)| {
        Box::pin(async move { service::list_archived_tasks(&host, &agent_id, before.as_ref()) })
    });
    channel(registry, host, READ, inputs::agent_task, |host, input| {
        Box::pin(async move { service::read_task(&host, &input.agent_id, &input.task_id) })
    });
    channel(registry, host, READ_PAGE, inputs::read_page, |host, input| {
        Box::pin(async move {
            service::read_task_page(&host, &input.agent_id, &input.task_id, &input.before_message_id, input.limit, &json!({}))
        })
    });
    channel(registry, host, READ_AROUND, inputs::read_around, |host, input| {
        Box::pin(async move {
            service::read_task_around(&host, &input.agent_id, &input.task_id, &input.message_id, input.limit, &json!({}))
        })
    });
    channel(registry, host, START, inputs::start, |host, input| {
        Box::pin(async move {
            // As `agent:send-message`: the services are ready, and the message has the signed-in person as sender.
            crate::startup::ready(&host).await;
            let sender = crate::identity::conversation_sender(&host).await?.unwrap_or(Value::Null);
            service::start_task(&host, input, sender, None, false).await
        })
    });
    channel(registry, host, RUN_QUEUED_MESSAGE, inputs::run_queued_message, |host, (agent_id, delivery_id)| {
        Box::pin(async move { service::run_queued_message_as_task(&host, &agent_id, &delivery_id).await })
    });
    channel(registry, host, BRANCH, inputs::branch, |host, input| {
        Box::pin(async move { service::branch_agent_task(&host, &input).await })
    });
    channel(registry, host, STOP, inputs::agent_task, |host, input| {
        Box::pin(async move { done(service::stop_task(&host, &input.agent_id, &input.task_id).await) })
    });
    channel(registry, host, CLOSE, inputs::agent_task, |host, input| {
        Box::pin(async move { done(service::close_task(&host, &input.agent_id, &input.task_id).await) })
    });
    channel(registry, host, REOPEN, inputs::agent_task, |host, input| {
        Box::pin(async move { done(service::reopen_task(&host, &input.agent_id, &input.task_id)) })
    });
    channel(registry, host, RENAME, inputs::rename, |host, (input, title)| {
        Box::pin(async move { done(service::rename_task(&host, &input.agent_id, &input.task_id, &title)) })
    });
    channel(registry, host, DELETE, inputs::agent_task, |host, input| {
        Box::pin(async move { done(service::delete_task(&host, &input.agent_id, &input.task_id).await) })
    });
    channel(registry, host, READS, agent_id, |host, agent_id| {
        Box::pin(async move { service::list_agent_task_reads(&host, &agent_id).await })
    });
    channel(registry, host, MARK_READ, inputs::mark_read, |host, (input, through)| {
        Box::pin(async move { service::mark_agent_task_read(&host, &input.agent_id, &input.task_id, &through).await })
    });
    channel(registry, host, COMPACT_CONTEXT, inputs::agent_task, |host, input| {
        Box::pin(async move { done(service::compact_task_context(&host, &input.agent_id, &input.task_id).await) })
    });
}
