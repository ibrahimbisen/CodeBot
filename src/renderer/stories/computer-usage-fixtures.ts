import {
  AVATAR_HUES,
  type ComputerUsage,
  type ComputerUsageDivision,
  type ComputerUsagePart,
} from "@codebot/contracts/ipc";

const NAMES = ["Ada", "Max", "Release helper", "Mia", "Data clean-up", "Leo", "Night tests", "Eva"];
const WHOLE = 10_000;

function agents(count: number, used: number): ComputerUsagePart[] {
  const weights = Array.from({ length: count }, (_, index) => 1 / (index + 1) ** 1.3);
  const total = weights.reduce((sum, weight) => sum + weight, 0);
  return weights.map((weight, index) => ({
    kind: "agent",
    share: Math.round((weight / total) * used),
    agents: [
      {
        id: `agent-${index}`,
        name: NAMES[index] ?? `Agent ${index + 1}`,
        look: { avatarSeed: `seed:${index}`, avatarHue: AVATAR_HUES[(index * 3) % AVATAR_HUES.length] ?? null },
      },
    ],
  }));
}

function division(count: number, usedByAgents: number, app: number, rest: number): ComputerUsageDivision {
  const parts: ComputerUsagePart[] = [
    ...agents(count, usedByAgents),
    { kind: "app", share: app, agents: [] },
    { kind: "rest", share: rest, agents: [] },
  ];
  const used = parts.reduce((sum, part) => sum + part.share, 0);
  return {
    parts: [...parts, { kind: "free", share: WHOLE - used, agents: [] }],
    programs: [
      { name: "Xcode", share: Math.round(rest / 2) },
      { name: "Google Chrome", share: Math.round(rest / 4) },
    ],
  };
}

export function computerUsageFixture(count: number): ComputerUsage {
  return {
    cpu: division(count, 5_500, 480, 2_000),
    memory: division(count, 3_200, 900, 2_600),
    memoryTotalBytes: 16 * 1024 ** 3,
  };
}

export function memberUsageFixture(): ComputerUsage {
  const usage = computerUsageFixture(1);
  const parts: ComputerUsagePart[] = [
    ...agents(1, 2_000),
    { kind: "other-agents", share: 3_500, agents: [] },
    { kind: "app", share: 500, agents: [] },
    { kind: "rest", share: 2_000, agents: [] },
    { kind: "free", share: 2_000, agents: [] },
  ];
  return { ...usage, cpu: { parts, programs: [] } };
}
