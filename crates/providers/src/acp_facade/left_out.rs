//! `#leaveOutFailedMcpServer`: an MCP server that the Antigravity CLI cannot start, or one with a tool whose input format
//! Google does not take, stops every turn of its session. The turn then runs again without that server.
use super::stale::Resend;
use super::*;
use std::cmp::Reverse;

const TOOL_PREFIX: &str = "mcp_";

struct Failed {
    server: Value,
    /// What the app hears about it (`{name, reason}` or `{name, tool}`).
    report: Value,
    /// The agent keeps the tools of the server for its whole process.
    needs_new_process: bool,
}

fn name_of(server: &Value) -> &str {
    server.get("name").and_then(Value::as_str).unwrap_or_default()
}

impl AcpFacade {
    fn given_servers(&self, open: &OpenParams) -> Vec<Value> {
        open.mcp_servers.clone().unwrap_or_else(|| self.inner.options.mcp_servers.clone())
    }

    /// What the failures of Gemini need from the app, for a session with these servers.
    pub(super) fn gemini_facts(&self, open: &OpenParams) -> Option<TurnFacts> {
        let gemini = self.inner.options.gemini.as_ref()?;
        let names = |servers: &[Value]| servers.iter().map(|server| name_of(server).to_string()).filter(|name| !name.is_empty()).collect();
        Some(TurnFacts {
            app_data: Some(gemini.app_data.clone()),
            uses_key: gemini.uses_key,
            servers: names(&self.given_servers(open)),
            bridge: names(&open.bridge_servers),
        })
    }

    /// The answer of the turn without the server that stopped it. `None`: the answer is no failure of a server that the
    /// app gave.
    pub(super) async fn answer_without_failed_server(
        &self,
        session: &str,
        held: &Arc<Mutex<Thread>>,
        serial: u64,
        result: &Result<Value, ClientError>,
        resend: &Resend,
    ) -> Option<Result<Value, ClientError>> {
        let failed = self.failed_server(session, held, serial, result.as_ref().ok()?).await?;
        let open = {
            let mut guard = held.lock().unwrap();
            let turn = {
                let mapper = guard.mapper.as_mut()?;
                mapper.forget_answer();
                mapper.turn_id().to_string()
            };
            guard.open.left_out.retain(|(server, _)| *server != failed.server);
            guard.open.left_out.push((failed.server.clone(), turn));
            let servers = self.given_servers(&guard.open).into_iter().filter(|server| *server != failed.server).collect();
            OpenParams { mcp_servers: Some(servers), ..guard.open.clone() }
        };
        let mut report = failed.report;
        report["threadId"] = json!(session);
        self.emit(FacadeEvent::Notification(Notification { method: MCP_SERVER_FAILED_METHOD.into(), params: report }));
        let starts_again = failed.needs_new_process && self.inner.options.one_chat;
        if starts_again && let Err(error) = self.restart_agent().await {
            let message = error.to_string();
            self.abandon_turn(session, held, serial, "failed", Some(message.clone()), None);
            self.end_agent_process(message);
            return Some(Err(error));
        }
        let resumed = self.resume_with(session, open, &resend.params).await;
        if resumed.is_err() {
            held.lock().unwrap().needs_resume = true;
        }
        if !Self::turn_running(held, serial) {
            return Some(Ok(json!({"stopReason": "cancelled"})));
        }
        Some(match resumed {
            Ok(()) => self.prompt_again(session, held, serial, resend).await,
            Err(error) => Err(error),
        })
    }

    /// `#failedMcpServer`.
    async fn failed_server(&self, session: &str, held: &Arc<Mutex<Thread>>, serial: u64, response: &Value) -> Option<Failed> {
        if !self.supports_session_resume() {
            return None;
        }
        let (answer, facts, given, earlier, cwd) = {
            let guard = held.lock().unwrap();
            let mapper = guard.mapper.as_ref().filter(|_| guard.turn_serial == serial)?;
            let (answer, facts) = mapper.only_failure(response)?;
            let earlier: Vec<Value> =
                guard.open.left_out.iter().filter(|(_, turn)| turn != mapper.turn_id()).map(|(server, _)| server.clone()).collect();
            (answer, facts, self.given_servers(&guard.open), earlier, guard.cwd.clone())
        };
        if let Some((name, reason)) = acp_gemini::mcp_load_failure(&answer) {
            let server = given.into_iter().find(|server| name_of(server) == name)?;
            return Some(Failed { server, report: json!({"name": name, "reason": reason}), needs_new_process: false });
        }
        let refusable: Vec<Value> = given.into_iter().chain(earlier).collect();
        if refusable.is_empty() {
            return None;
        }
        let session = session.to_string();
        let found = tokio::task::spawn_blocking(move || {
            let mut names: Vec<String> = refusable.iter().map(|server| name_of(server).to_string()).collect();
            names.extend(acp_gemini::own_mcp_server_names(facts.app_data.as_deref().and_then(std::path::Path::parent), &cwd));
            names.sort_by_key(|name| Reverse(name.len()));
            facts.refused_tools(&answer, &session).into_iter().find_map(|tool| {
                let tool = tool.strip_prefix(TOOL_PREFIX)?;
                let of = |name: &String| tool.strip_prefix(name.as_str()).and_then(|rest| rest.strip_prefix('_')).map(str::to_string);
                let (name, tool) = names.iter().find_map(|name| Some((name, of(name)?)))?;
                let server = refusable.iter().find(|server| name_of(server) == name)?;
                Some(Failed { server: server.clone(), report: json!({"name": name, "tool": tool}), needs_new_process: true })
            })
        });
        found.await.ok().flatten()
    }
}
