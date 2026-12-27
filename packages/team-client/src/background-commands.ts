import type { AgentBackgroundProcess, AgentRuntimeSnapshot } from "@codebot/contracts/ipc";

/** A command that the agent's computer counts as background work but does not list (an older CodeBot on it). */
export const UNLISTED_BACKGROUND_KIND = "unlisted";

/**
 * The background commands of a runtime snapshot: the one source for the window and the Dynamic Island. A chat that
 * waits for background work while its agent has no listed command and no running subagent has a command that the
 * computer does not list.
 */
export function snapshotBackgroundProcesses(
  snapshot: Pick<AgentRuntimeSnapshot, "backgroundProcesses" | "backgroundWork" | "subagentTurns">,
): AgentBackgroundProcess[] {
  const listed = snapshot.backgroundProcesses ?? [];
  const explained = new Set(listed.filter((process) => process.status === "running").map((process) => process.agentId));
  for (const { agentId, running } of snapshot.subagentTurns ?? []) if (running !== 0) explained.add(agentId);
  const unlisted = (snapshot.backgroundWork ?? [])
    .filter((work) => !explained.has(work.agentId))
    .map(
      ({ agentId, taskId, since }): AgentBackgroundProcess => ({
        agentId,
        id: `${UNLISTED_BACKGROUND_KIND}:${taskId ?? agentId}`,
        kind: UNLISTED_BACKGROUND_KIND,
        title: "",
        command: null,
        status: "running",
        startedAt: new Date(since).toISOString(),
        endedAt: null,
        exitCode: null,
        summary: null,
        output: null,
      }),
    );
  return [...listed, ...unlisted];
}
