import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { AgentAccessLevel, ProjectShareEntry, TeamRole } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { canReadChat, effectiveAccess, type ProjectIndex, projectAccess, satisfies } from "./project-share-access";
import type { ProjectShareRecord, ProjectShareServerState } from "./project-share-store";

interface CaseFile {
  count: number;
  inputs: [string, (string | boolean)[]][];
  answers: Record<string, [string, string, boolean, string[], number]>;
  codes: string;
}

const cases: CaseFile = JSON.parse(
  readFileSync(join(__dirname, "../../scripts/fixtures/project-sharing-cases.json"), "utf8"),
);

function levelOf(value: string | boolean): AgentAccessLevel {
  return value === "view" || value === "chat" || value === "manage" ? value : "none";
}

const OWN: Record<string, ProjectShareEntry | null> = {
  none: null,
  "view-picked-0": { level: "view", chats: { all: false, main: [], tasks: [] } },
  "chat-picked": { level: "chat", chats: { all: false, main: ["g1"], tasks: ["t1"] } },
  "view-all": { level: "view", chats: { all: true } },
  "chat-all": { level: "chat", chats: { all: true } },
  "manage-all": { level: "manage", chats: { all: true } },
};
const EVERYONE: Record<string, ProjectShareEntry | null> = {
  none: null,
  "view-picked": { level: "view", chats: { all: false, main: [], tasks: ["t2"] } },
  "chat-picked": { level: "chat", chats: { all: false, main: [], tasks: ["t2"] } },
  "view-all": { level: "view", chats: { all: true } },
};

function run(row: Record<string, string | boolean>) {
  const role: TeamRole = row.who === "own" ? "owner" : row.who === "adm" ? "admin" : "member";
  const id = row.who === "powner" ? "pown" : "b";
  const record: ProjectShareRecord = {
    everyone: EVERYONE[String(row.everyoneEntry)] ?? null,
    members: {},
    started: {},
    trustedFullAccess: false,
  };
  const own = OWN[String(row.ownEntry)];
  if (own) record.members[id] = own;
  if (row.started !== "none") record.started[id] = { tasks: ["t4"], hidden: row.started === "hidden" ? ["t4"] : [] };
  const shares: ProjectShareServerState | "damaged" =
    row.file === "damaged" ? "damaged" : { revision: 7, projects: { p1: record } };
  const index: ProjectIndex | null =
    row.file === "noindex"
      ? null
      : {
          projectOfAgent: (agentId) => (row.place === "outside" || agentId !== "g1" ? undefined : "p1"),
          project: (projectId) =>
            projectId === "p1" ? { ownerId: "pown", archived: row.place === "archived" } : undefined,
        };
  return effectiveAccess({
    member: row.who === "gone" ? null : { id, role },
    agentId: "g1",
    index,
    shares,
    agentAccess: () => levelOf(row.agentAccess ?? "none"),
    capability: row.capability === true,
  });
}

describe("effectiveAccess", () => {
  it("answers all rows of the shared case file", () => {
    expect(cases.count).toBe(25920);
    expect(cases.codes).toHaveLength(cases.count);
    const failures: string[] = [];
    for (let n = 0; n < cases.count; n++) {
      const row: Record<string, string | boolean> = {};
      let rest = n;
      for (const [name, values] of cases.inputs.toReversed()) {
        const value = values[rest % values.length];
        if (value !== undefined) row[name] = value;
        rest = Math.floor(rest / values.length);
      }
      const answer = cases.answers[cases.codes.charAt(n)];
      if (!answer) throw new Error(`No answer for row ${n}`);
      const [level, scope, main, tasks, rule] = answer;
      const got = run(row);
      const ok =
        got.level === level &&
        got.scope.kind === scope &&
        got.rule === rule &&
        (got.scope.kind !== "scoped" ||
          (got.scope.main === main && [...got.scope.tasks].sort().join() === [...tasks].sort().join()));
      if (!ok) failures.push(`${n} ${JSON.stringify(row)} got ${got.level}/${got.scope.kind}/${got.rule}`);
    }
    expect(failures.slice(0, 5)).toEqual([]);
  });

  it("never gives a started chat of one person to another", () => {
    const index: ProjectIndex = {
      projectOfAgent: () => "p1",
      project: () => ({ ownerId: "pown", archived: false }),
    };
    const shares: ProjectShareServerState = {
      revision: 1,
      projects: {
        p1: {
          everyone: { level: "chat", chats: { all: false, main: [], tasks: ["t2"] } },
          members: {},
          started: { b: { tasks: ["t4"], hidden: [] } },
          trustedFullAccess: false,
        },
      },
    };
    const answer = effectiveAccess({
      member: { id: "c", role: "member" },
      agentId: "g1",
      index,
      shares,
      agentAccess: () => "none",
      capability: true,
    });
    expect(answer.scope.kind === "scoped" && [...answer.scope.tasks]).toEqual(["t2"]);
  });

  it("reads chats by scope", () => {
    const scope = { kind: "scoped", main: false, tasks: new Set(["t1"]) } as const;
    expect(canReadChat(scope, "main")).toBe(false);
    expect(canReadChat(scope, { taskId: "t1" })).toBe(true);
    expect(canReadChat({ kind: "full" }, "main")).toBe(true);
    expect(canReadChat({ kind: "none" }, "main")).toBe(false);
  });

  it("gives project levels", () => {
    const shares: ProjectShareServerState = {
      revision: 1,
      projects: {
        p1: {
          everyone: null,
          members: { b: { level: "chat", chats: { all: false, main: [], tasks: [] } } },
          started: {},
          trustedFullAccess: false,
        },
      },
    };
    const project = { ownerId: "pown", archived: false };
    const access = projectAccess({ id: "b", role: "member" }, project, "p1", shares, true);
    expect(access).toEqual({ level: "chat", chats: "picked" });
    expect(satisfies(access, "view")).toBe(true);
    expect(satisfies(access, "manage")).toBe(false);
    expect(projectAccess({ id: "b", role: "member" }, project, "p1", shares, false).level).toBeNull();
    expect(
      projectAccess({ id: "b", role: "member" }, { ...project, archived: true }, "p1", shares, true).level,
    ).toBeNull();
    expect(projectAccess({ id: "pown", role: "member" }, project, "p1", "damaged", false).level).toBe("owner");
    expect(projectAccess({ id: "z", role: "member" }, project, "p1", shares, true).level).toBeNull();
  });
});
