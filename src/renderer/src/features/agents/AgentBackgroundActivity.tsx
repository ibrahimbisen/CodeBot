import {
  type BackgroundProcess,
  CONVERSATION_SUBAGENTS_ITEM_TYPE,
  type ConversationSubagent,
} from "@codebot/contracts/ipc";
import { BackgroundActivityPanel } from "@codebot/ui/features/agents/BackgroundActivity";
import { createEffect, createMemo, createSignal, createUniqueId, onCleanup, onSettled, untrack } from "solid-js";
import { useTurns } from "../../turns";
import { useAgentTasks } from "../agent-tasks/agent-tasks-context";
import { backgroundWorkKey } from "../conversation/background-work-key";
import { canManageStorage, serverHasBackgroundProcesses } from "../files/storage-usage";
import { serverCanAdminister } from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";
import { useRunningSubagents, useSubagentLists } from "./agent-activity";
import { useAgents } from "./agents-context";
import { agentsPort } from "./agents-port";
import { backgroundSubagents, newestFirst, threadsToRead } from "./background-activity";
import type { SubagentConversation } from "./running-subagents";

const EARLIER_PAGE_SIZE = 50;

export function AgentBackgroundActivity(props: { agentId: string; conversation?: SubagentConversation | undefined }) {
  const { backgroundProcesses, backgroundWork } = useTurns();
  const agentTasks = useAgentTasks();
  const countRunning = useRunningSubagents();
  const { activeServer } = useServers();
  const { agentList } = useAgents();
  const subagentLists = useSubagentLists();
  const [earlier, setEarlier] = createSignal<ConversationSubagent[][]>([]);
  const [programs, setPrograms] = createSignal<BackgroundProcess[]>([]);
  const running = createMemo(() =>
    props.conversation ? countRunning.of(props.agentId, props.conversation) : countRunning.total(props.agentId),
  );
  const tasks = () => {
    const taskId = props.conversation?.taskId;
    const list = agentTasks.snapshot(props.agentId)?.tasks;
    return taskId === undefined ? list : list?.filter((task) => task.id === taskId);
  };
  const threadTitles = createMemo(() => {
    const titles = new Map<string, string>();
    if (props.conversation) return titles;
    for (const task of tasks() ?? [])
      for (const list of subagentLists(props.agentId, task.id))
        for (const subagent of list ?? []) titles.set(subagent.id, task.title);
    return titles;
  });
  const subagents = createMemo(() =>
    backgroundSubagents([
      ...(props.conversation?.taskId ? [] : earlier()),
      ...subagentLists(props.agentId, props.conversation?.taskId),
    ]),
  );
  const unlistedThreads = createMemo(() => {
    const count = running() ?? 0;
    const listed = subagents().filter((subagent) => subagent.status === "running").length;
    if (listed === count) return "";
    const agentId = props.agentId;
    const work = backgroundWork();
    const ids = threadsToRead(tasks(), (task) => backgroundWorkKey(agentId, task.id) in work).map((task) => task.id);
    return ids.length > 0 ? [count, ...ids.sort()].join("\n") : "";
  });
  const owner = createUniqueId();
  const shownThreads = new Set<string>();
  createEffect(unlistedThreads, (key) => {
    const agentId = untrack(() => props.agentId);
    const ids = key.split("\n").slice(1);
    for (const id of ids) shownThreads.add(id);
    agentTasks.showConversations([...shownThreads], owner);
    for (const id of ids) agentTasks.openTask(agentId, id);
  });
  onCleanup(() => agentTasks.showConversations([], owner));
  let pageRequest = 0;
  createEffect(running, () => {
    if (untrack(() => props.conversation?.taskId)) return;
    const request = ++pageRequest;
    agentsPort()
      .agent.readConversationPage({
        agentId: untrack(() => props.agentId),
        anchor: { type: "latest" },
        limit: EARLIER_PAGE_SIZE,
      })
      .then((page) => {
        if (request !== pageRequest) return;
        setEarlier(
          page.messages.flatMap((message) =>
            message.itemType === CONVERSATION_SUBAGENTS_ITEM_TYPE && message.subagents ? [message.subagents] : [],
          ),
        );
      })
      .catch(() => undefined);
  });
  onCleanup(() => {
    pageRequest += 1;
  });
  onSettled(() => {
    let current = true;
    const agentId = untrack(() => props.agentId);
    if (untrack(() => agentTasks.available() && !agentTasks.snapshot(agentId))) void agentTasks.loadTasks(agentId);
    const server = untrack(activeServer);
    if (
      serverHasBackgroundProcesses(server) &&
      canManageStorage(server) &&
      (server.kind === "local" || server.state === "online")
    )
      agentsPort()
        .backgroundProcesses.list(server.id)
        .then((listed) => {
          if (current) setPrograms((listed ?? []).filter((program) => program.agentId === agentId));
        })
        .catch(() => undefined);
    return () => {
      current = false;
    };
  });
  // Only an agent on this computer has the subagent controls; a joined server has no route for them, only one that
  // stops a background command. Claude stops one subagent by its task and keeps a transcript. Codex stops the child thread (the card ID) and keeps no transcript for the screen.
  const provider = () =>
    activeServer()?.kind === "local" ? agentList().find((agent) => agent.id === props.agentId)?.provider : undefined;
  const stopsCommands = () =>
    serverCanAdminister(activeServer(), "agent-background-stop-v1") &&
    agentList().find((agent) => agent.id === props.agentId)?.provider === "claude";
  const stopKey = (subagent: ConversationSubagent) => (provider() === "codex" ? subagent.id : subagent.taskId);
  const canStop = (subagent: ConversationSubagent) =>
    (provider() === "claude" || provider() === "codex") && stopKey(subagent) !== undefined;
  const stopSubagents = async (stopped: readonly ConversationSubagent[]) => {
    const taskIds = stopped.flatMap((subagent) => stopKey(subagent) ?? []);
    if (taskIds.length > 0) await agentsPort().agent.stopSubagents({ agentId: props.agentId, taskIds });
  };
  const stopProcess = async (process: { id: string }) => {
    await agentsPort().agent.stopSubagents({ agentId: props.agentId, taskIds: [process.id] });
  };
  const readTranscript = (subagent: ConversationSubagent) =>
    agentsPort().agent.readSubagentTranscript({ agentId: props.agentId, taskId: subagent.taskId ?? "" });
  const ownsProcesses = () => !props.conversation?.taskId;
  const processes = createMemo(() => (ownsProcesses() ? newestFirst(backgroundProcesses()[props.agentId] ?? []) : []));
  return (
    <BackgroundActivityPanel
      subagents={subagents()}
      subagentsRunning={running() ?? 0}
      subagentThread={(id) => threadTitles().get(id)}
      processes={processes()}
      programs={ownsProcesses() ? programs() : []}
      onStopSubagents={provider() === "claude" || provider() === "codex" ? stopSubagents : undefined}
      canStopSubagent={canStop}
      onStopProcess={stopsCommands() ? stopProcess : undefined}
      readTranscript={provider() === "claude" ? readTranscript : undefined}
    />
  );
}
