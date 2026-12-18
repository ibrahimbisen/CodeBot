import { DRAFT_THREAD_ID, MAIN_THREAD_ID } from "@codebot/ui/features/conversation/threads/thread-types";
import { createEffect, createSignal, untrack } from "solid-js";
import { useAgentTasks } from "../agent-tasks/agent-tasks-context";
import { useAgentThreads } from "../agent-threads/agent-threads-context";
import { useAgents } from "../agents/agents-context";
import { agentProjectScope } from "./project-scope";

export interface EndedChat {
  agentId: string;
  owner: string | null;
  project: string;
  reason: "gone" | "thread" | "main";
}

/** Watches the open chat of a member. It names the chat when the owner takes it away while it is open. */
export function createEndedChat() {
  const { activeAgentId, agentList, agentListSettled } = useAgents();
  const tasks = useAgentTasks();
  const threads = useAgentThreads();
  const [ended, setEnded] = createSignal<EndedChat | null>(null);
  const remembered = new Map<string, { owner: string | null; project: string }>();

  createEffect(
    () => {
      const agentId = activeAgentId();
      const listed = agentId !== "" && agentList().some((agent) => agent.id === agentId);
      const scope = listed ? agentProjectScope(agentId) : null;
      return {
        agentId,
        listed,
        settled: agentListSettled(),
        scope,
        mainOpen: scope === null || !scope.picked || (scope.mainChatKnown && scope.mainChatShared),
        thread: listed ? threads.activeId(agentId) : MAIN_THREAD_ID,
      };
    },
    (next, previous) => {
      if (!next.agentId) return;
      const current = untrack(ended);
      if (current && current.agentId !== next.agentId) setEnded(null);
      if (next.scope) remembered.set(next.agentId, { owner: next.scope.ownerName, project: next.scope.projectName });
      const end = (reason: EndedChat["reason"], own: { owner: string | null; project: string } | undefined) => {
        if (own) setEnded({ agentId: next.agentId, owner: own.owner, project: own.project, reason });
      };
      if (!next.listed) {
        if (next.settled) end("gone", remembered.get(next.agentId));
        return;
      }
      if (current?.reason === "gone" && current.agentId === next.agentId) setEnded(null);
      if (!previous || previous.agentId !== next.agentId || !next.scope) return;
      const own = { owner: next.scope.ownerName, project: next.scope.projectName };
      if (previous.mainOpen && !next.mainOpen && previous.scope?.mainChatKnown) {
        end("main", own);
        return;
      }
      const wasThread = previous.thread !== MAIN_THREAD_ID && previous.thread !== DRAFT_THREAD_ID;
      if (!wasThread || next.thread === previous.thread) return;
      const snapshot = untrack(() => tasks.snapshot(next.agentId));
      if (snapshot && !snapshot.tasks.some((task) => task.id === previous.thread)) end("thread", own);
    },
  );

  return { ended, close: () => setEnded(null) };
}
