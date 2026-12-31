import type { ComputerUsageDivision, ComputerUsagePart, ServerSummary } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import {
  computersToMeasure,
  computerUsageReadable,
  computerUsageRows,
  computerUsageState,
} from "./computer-usage-model";

function agent(id: string, share: number): ComputerUsagePart {
  return { kind: "agent", share, agents: [{ id, name: id, look: null }] };
}

function division(...parts: ComputerUsagePart[]): ComputerUsageDivision {
  const used = parts.reduce((sum, part) => sum + part.share, 0);
  return { parts: [...parts, { kind: "free", share: 10_000 - used, agents: [] }], programs: [] };
}

function server(change: Partial<ServerSummary>, capabilities: string[] = ["machine-usage-v1"]): ServerSummary {
  return {
    id: "s1",
    name: "Studio",
    notificationsMuted: false,
    notificationsMutedUntil: null,
    notificationLevel: "all",
    kind: "remote",
    state: "online",
    apiUrl: null,
    remoteDesktopAvailable: false,
    logoUrl: null,
    role: "owner",
    active: false,
    compatibility: {
      localAppVersion: "1.0.0",
      hostAppVersion: "1.0.0",
      localProtocol: { minimum: 1, maximum: 12 },
      hostProtocol: { minimum: 1, maximum: 12 },
      negotiatedProtocol: 12,
      capabilities,
    },
    issue: null,
    ...change,
  };
}

function total(rows: { percent: number }[]): number {
  return rows.reduce((sum, row) => sum + row.percent, 0);
}

describe("the rows of the use of a computer", () => {
  it("puts the largest part first and the free part last", () => {
    const rows = computerUsageRows(
      division(agent("b", 500), { kind: "rest", share: 2_000, agents: [] }, agent("a", 5_000)),
    );
    expect(rows.map((row) => [row.id, row.percent])).toEqual([
      ["agent:a", 50],
      ["rest", 20],
      ["agent:b", 5],
      ["free", 25],
    ]);
  });

  it("makes 100 percent with uneven shares and with thirty agents", () => {
    const uneven = computerUsageRows(division(agent("a", 3_333), agent("b", 3_333), agent("c", 3_333)));
    expect(total(uneven)).toBe(100);
    const many = computerUsageRows(
      division(...Array.from({ length: 30 }, (_, index) => agent(`a${index}`, 310 - index))),
    );
    expect(total(many)).toBe(100);
    expect(many.filter((row) => row.kind === "agent")).toHaveLength(8);
    expect(many.filter((row) => row.kind === "other-agents")).toHaveLength(1);
    expect(many.reduce((sum, row) => sum + row.share, 0)).toBe(10_000);
  });

  it("puts small agents together, but names a single small one", () => {
    const together = computerUsageRows(division(agent("a", 4_000), agent("b", 40), agent("c", 30)));
    expect(together.map((row) => row.id)).toEqual(["agent:a", "other-agents", "free"]);
    const single = computerUsageRows(division(agent("a", 4_000), agent("b", 40)));
    expect(single.map((row) => row.id)).toEqual(["agent:a", "agent:b", "free"]);
    const hidden = computerUsageRows(
      division(agent("a", 4_000), agent("b", 40), { kind: "other-agents", share: 1_000, agents: [] }),
    );
    expect(hidden.map((row) => [row.id, row.share])).toEqual([
      ["agent:a", 4_000],
      ["other-agents", 1_040],
      ["free", 4_960],
    ]);
  });
});

describe("the computers with the use by agent", () => {
  it("measures no computer when the setting is off and no older host at all", () => {
    const servers = [
      server({ id: "new" }),
      server({ id: "old" }, ["machine-load-v1"]),
      server({ id: "away", state: "offline" }),
    ];
    expect(computersToMeasure(servers, true)).toEqual(["new"]);
    expect(computersToMeasure(servers, false)).toEqual([]);
  });

  it("leaves out an older host, an offline host and a setting that is off", () => {
    const usage = { cpu: division(agent("a", 100)), memory: null, memoryTotalBytes: null };
    expect(computerUsageReadable(server({}, ["machine-load-v1"]))).toBe(false);
    expect(computerUsageState(server({}, ["machine-load-v1"]), true, undefined)).toBeNull();
    expect(computerUsageState(server({ state: "offline" }), true, usage)).toBeNull();
    expect(computerUsageState(server({}), false, usage)).toBeNull();
    expect(computerUsageState(server({}), true, "none")).toBeNull();
    expect(computerUsageState(server({}), true, undefined)).toEqual({ kind: "loading" });
    expect(computerUsageState(server({ role: "member" }), true, usage)).toEqual({ kind: "reading", usage });
    expect(computerUsageReadable(server({ kind: "local" }, []))).toBe(true);
  });
});
