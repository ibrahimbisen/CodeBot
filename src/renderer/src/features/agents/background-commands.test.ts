import type { AgentRuntimeSnapshot } from "@codebot/contracts/ipc";
import { snapshotBackgroundProcesses } from "@codebot/team-client/background-commands";
import { DynamicIslandCoordinator } from "@codebot/team-client/dynamic-island-coordinator";
import { describe, expect, it } from "vitest";
import { processesByAgent, runningProcessCounts } from "./background-activity";

const since = Date.parse("2026-12-25T09:00:00.000Z");

function snapshot(part: Partial<AgentRuntimeSnapshot>): AgentRuntimeSnapshot {
  const agents = ["listed", "unlisted", "helpers"].map((id) => ({
    id,
    name: id,
    notifications: true,
    preview: "",
    updatedAt: null,
    avatarSeed: id,
    avatarHue: null,
    avatarUrl: null,
  }));
  return {
    agents,
    activeTurns: [],
    work: [],
    latestMessages: [],
    attentionComplete: true,
    pendingPrompts: [],
    pendingApprovals: [],
    pendingBrowserTakeovers: [],
    failedTurns: [],
    ...part,
  };
}

const joined = snapshot({
  backgroundWork: ["listed", "unlisted", "helpers"].map((agentId) => ({ agentId, taskId: null, since })),
  backgroundProcesses: [
    {
      agentId: "listed",
      id: "b1",
      kind: "local_bash",
      title: "Dev server",
      command: "npm run dev",
      status: "running",
      startedAt: "2026-12-25T09:00:00.000Z",
      endedAt: null,
      exitCode: null,
      summary: null,
      output: null,
    },
  ],
  subagentTurns: [{ agentId: "helpers", turnId: "t1", running: 2 }],
});

function island(value: AgentRuntimeSnapshot) {
  const text = () => ({
    taskWorking: "Working",
    subagentsRunning: (count: number) => `${count} subagents`,
    backgroundRunning: (count: number) => `${count} commands`,
    questionHeader: "",
    questionText: "",
    optionFallback: () => "",
    takeoverTitle: "",
    takeoverDetail: "",
    failureTitle: "",
    failureDetail: "",
    approvalCommand: "",
    approvalFileChange: "",
    approvalPermissions: "",
    errorMessage: () => "",
  });
  const coordinator = new DynamicIslandCoordinator(text);
  coordinator.applyEvent({ serverId: "pc", event: { type: "runtime-snapshot", snapshot: value } }, "local");
  const working = coordinator.presentation(["pc"], { board: true }).board?.working ?? [];
  return Object.fromEntries(working.map((item) => [item.agent.id, item.background]));
}

describe("background commands of a snapshot", () => {
  const window = () => runningProcessCounts(processesByAgent(snapshotBackgroundProcesses(joined)));

  it("gives the window and the island the same counts", () => {
    expect(window()).toEqual({ listed: 1, unlisted: 1 });
    expect(island(joined)).toEqual({ listed: 1, unlisted: 1, helpers: 0 });
  });

  it("shows no command after the computer reports none", () => {
    const ended = snapshot({ backgroundWork: [], backgroundProcesses: [] });
    expect(snapshotBackgroundProcesses(ended)).toEqual([]);
    expect(island(ended)).toEqual({});
  });
});
