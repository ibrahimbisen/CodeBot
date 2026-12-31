import type {
  ComputerUsage,
  ComputerUsageAgent,
  ComputerUsageDivision,
  ComputerUsagePart,
  ServerSummary,
} from "@codebot/contracts/ipc";
import { MACHINE_USAGE_CAPABILITY, MACHINE_USAGE_LIMITS } from "@codebot/contracts/team-protocol/machine-usage-v1";
import { isGuestChatServer, serverSupportsCapability } from "../servers/server-capabilities";

export const COMPUTER_USAGE_METRICS = ["cpu", "memory"] as const;
export type ComputerUsageMetric = (typeof COMPUTER_USAGE_METRICS)[number];

export type ComputerUsageState = { kind: "loading" } | { kind: "reading"; usage: ComputerUsage };

export type ComputerUsageReading = ComputerUsage | "none";

export const NAMED_PARTS_MAX = 8;
const NAMED_SHARE_MIN = MACHINE_USAGE_LIMITS.whole / 100;

export interface ComputerUsageRow {
  id: string;
  kind: ComputerUsagePart["kind"];
  agents: ComputerUsageAgent[];
  share: number;
  percent: number;
  programs: string[];
}

export function computerUsageReadable(server: ServerSummary): boolean {
  return (
    server.state === "online" && (server.kind === "local" || serverSupportsCapability(server, MACHINE_USAGE_CAPABILITY))
  );
}

export function computersToMeasure(servers: readonly ServerSummary[], shown: boolean): string[] {
  return shown
    ? servers.filter((server) => !isGuestChatServer(server) && computerUsageReadable(server)).map((server) => server.id)
    : [];
}

export function computerUsageState(
  server: ServerSummary,
  shown: boolean,
  reading: ComputerUsageReading | undefined,
): ComputerUsageState | null {
  if (!shown || !computerUsageReadable(server) || reading === "none") return null;
  return reading === undefined ? { kind: "loading" } : { kind: "reading", usage: reading };
}

function wholePercents(shares: readonly number[]): number[] {
  const exact = shares.map((share) => (share * 100) / MACHINE_USAGE_LIMITS.whole);
  const percents = exact.map(Math.floor);
  let missing = Math.round(exact.reduce((sum, percent) => sum + percent, 0)) - percents.reduce((a, b) => a + b, 0);
  const byRemainder = exact
    .map((percent, index) => ({ index, remainder: percent - Math.floor(percent) }))
    .sort((a, b) => b.remainder - a.remainder);
  for (const { index } of byRemainder) {
    if (missing <= 0) break;
    percents[index] = (percents[index] ?? 0) + 1;
    missing -= 1;
  }
  return percents;
}

function isNamed(part: ComputerUsagePart): boolean {
  return part.kind === "agent" || part.kind === "shared";
}

function partId(part: ComputerUsagePart): string {
  return [part.kind, ...part.agents.map((agent) => agent.id)].join(":");
}

export function computerUsageRows(division: ComputerUsageDivision): ComputerUsageRow[] {
  const byShare = [...division.parts].sort((a, b) => b.share - a.share);
  const named = byShare.filter(isNamed);
  const large = named.filter((part) => part.share >= NAMED_SHARE_MIN).slice(0, NAMED_PARTS_MAX);
  const small = named.filter((part) => !large.includes(part));
  const others = byShare.filter((part) => part.kind === "other-agents");
  const foldedParts = small.length === 1 && others.length === 0 && large.length < NAMED_PARTS_MAX ? [] : small;
  const folded = [...others, ...foldedParts].reduce((sum, part) => sum + part.share, 0);
  const parts = byShare.filter((part) => !others.includes(part) && !foldedParts.includes(part) && part.share > 0);
  if (folded > 0) parts.push({ kind: "other-agents", share: folded, agents: [] });
  const order = (part: ComputerUsagePart) => (part.kind === "free" ? 1 : 0);
  parts.sort((a, b) => order(a) - order(b) || b.share - a.share);
  const percents = wholePercents(parts.map((part) => part.share));
  return parts.map((part, index) => ({
    id: partId(part),
    kind: part.kind,
    agents: part.agents,
    share: part.share,
    percent: percents[index] ?? 0,
    programs: part.kind === "rest" ? division.programs.map((program) => program.name) : [],
  }));
}
