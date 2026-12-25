import type { AgentChecker, ControlAgentCheckerInput, StartAgentCheckerInput } from "@codebot/contracts/ipc";

export function mockChecker(input: StartAgentCheckerInput, number: number, now: number): AgentChecker {
  return {
    id: `checker-${number}`,
    agentId: input.agentId,
    message: input.message,
    intervalMinutes: input.intervalMinutes,
    onDone: input.onDone,
    hours: input.hours ?? null,
    count: input.count ?? null,
    maxMessages: input.count ?? 200,
    sent: 0,
    endsAt: new Date(now + (input.hours ?? 24) * 3_600_000).toISOString(),
    nextAt: new Date(now + input.intervalMinutes * 60_000).toISOString(),
    waiting: false,
    status: "running",
    endReason: null,
    endedAt: null,
  };
}

export function controlMockCheckers(
  checkers: readonly AgentChecker[],
  input: ControlAgentCheckerInput,
): AgentChecker[] {
  if (input.action === "remove") return checkers.filter((checker) => checker.id !== input.checkerId);
  const status = input.action === "pause" ? "paused" : input.action === "resume" ? "running" : "ended";
  return checkers.map((checker) =>
    checker.id === input.checkerId ? { ...checker, status, endReason: status === "ended" ? "stopped" : null } : checker,
  );
}
