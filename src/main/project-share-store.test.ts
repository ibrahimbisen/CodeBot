import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { ProjectShareEntry, SetProjectSharingInput } from "@codebot/contracts/ipc";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { Effect, Result } from "effect";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { ProjectShareStore, type ProjectShareWorld } from "./project-share-store";

const SERVER = "srv";
const world: ProjectShareWorld = {
  memberIds: new Set(["b", "c"]),
  projects: new Map([
    ["p1", { agentIds: new Set(["g1"]), taskIds: new Set(["t1", "t2", "t4", "t5"]) }],
    ["p2", { agentIds: new Set(["g2"]), taskIds: new Set() }],
  ]),
};
const picked = (level: ProjectShareEntry["level"], tasks: string[], main: string[] = []): ProjectShareEntry => ({
  level,
  chats: { all: false, main, tasks },
});
const input = (patch: Partial<SetProjectSharingInput> = {}): SetProjectSharingInput => ({
  projectId: "p1",
  revision: 0,
  everyone: null,
  members: [],
  ...patch,
});

let folder = "";
let path = "";
const open = async () => {
  const store = new ProjectShareStore(path);
  await Effect.runPromise(store.load());
  return store;
};
const run = <A, E>(effect: Effect.Effect<A, E>) => Effect.runPromise(Effect.result(effect));
const refusedKey = (result: Result.Result<unknown, unknown>): string | undefined => {
  if (Result.isSuccess(result)) return "ok";
  const failure = result.failure;
  if (!isDynamicRecord(failure)) return undefined;
  return typeof failure.key === "string" ? failure.key : String(failure._tag);
};

beforeEach(async () => {
  folder = await mkdtemp(join(tmpdir(), "project-shares-"));
  path = join(folder, "shares.json");
});
afterEach(() => rm(folder, { recursive: true, force: true }));

describe("ProjectShareStore", () => {
  it("saves a list, bumps the revision and reloads it", async () => {
    const store = await open();
    const saved = await run(
      store.set(
        SERVER,
        input({ everyone: picked("view", ["t2"]), members: [{ memberId: "b", ...picked("chat", ["t1"], ["g1"]) }] }),
        world,
        true,
      ),
    );
    expect(saved._tag).toBe("Success");
    const again = await open();
    const state = again.get(SERVER);
    expect(state.revision).toBe(1);
    expect(state.projects.p1?.members.b?.level).toBe("chat");
    expect(state.projects.p1?.trustedFullAccess).toBe(true);
  });

  it("refuses a stale revision and keeps the state", async () => {
    const store = await open();
    await run(
      store.set(SERVER, input({ members: [{ memberId: "b", level: "view", chats: { all: true } }] }), world, false),
    );
    const stale = await run(store.set(SERVER, input({ revision: 0 }), world, false));
    expect(refusedKey(stale)).toBe("ProjectShareStale");
    expect(store.get(SERVER).projects.p1?.members.b?.level).toBe("view");
  });

  it("refuses manage with a pick, an unknown member, an unknown chat, too many people", async () => {
    const store = await open();
    const manage = await run(
      store.set(SERVER, input({ members: [{ memberId: "b", ...picked("manage", ["t1"]) }] }), world, false),
    );
    expect(refusedKey(manage)).toBe("error.project.sharingManageNeedsAllChats");
    const member = await run(
      store.set(SERVER, input({ members: [{ memberId: "x", level: "view", chats: { all: true } }] }), world, false),
    );
    expect(refusedKey(member)).toBe("error.project.sharingUnknownMember");
    const chat = await run(store.set(SERVER, input({ everyone: picked("view", ["nope"]) }), world, false));
    expect(refusedKey(chat)).toBe("error.project.sharingUnknownChat");
    const many = Array.from({ length: 201 }, (_, n) => ({
      memberId: `m${n}`,
      level: "view" as const,
      chats: { all: true as const },
    }));
    const limit = await run(store.set(SERVER, input({ members: many }), world, false));
    expect(refusedKey(limit)).toBe("error.project.sharingLimit");
    expect(store.get(SERVER).revision).toBe(0);
  });

  it("records a started chat for the starter only and keeps the revision", async () => {
    const store = await open();
    await run(store.set(SERVER, input({ everyone: picked("chat", ["t2"]) }), world, false));
    await run(store.addStarted(SERVER, "p1", ["c"], "t5"));
    const state = store.get(SERVER);
    expect(state.revision).toBe(1);
    expect(state.projects.p1?.members).toEqual({});
    expect(state.projects.p1?.started).toEqual({ c: { tasks: ["t5"], hidden: [] } });
  });

  it("records nothing for a person with an all-chats entry or with no entry", async () => {
    const store = await open();
    await run(
      store.set(SERVER, input({ members: [{ memberId: "b", level: "chat", chats: { all: true } }] }), world, false),
    );
    await run(store.addStarted(SERVER, "p1", ["b", "c"], "t5"));
    expect(store.get(SERVER).projects.p1?.started).toEqual({});
  });

  it("refuses the 2001st started chat of one person", async () => {
    const store = await open();
    await run(store.set(SERVER, input({ everyone: picked("chat", []) }), world, false));
    const many = new Set(Array.from({ length: 2000 }, (_, n) => `x${n}`));
    const big: ProjectShareWorld = {
      ...world,
      projects: new Map([["p1", { agentIds: new Set(["g1"]), taskIds: many }]]),
    };
    for (const id of many) await run(store.addStarted(SERVER, "p1", ["c"], id));
    const over = await run(store.addStarted(SERVER, "p1", ["c"], "t5"));
    expect(refusedKey(over)).toBe("error.project.sharingChatLimit");
    expect(store.get(SERVER).projects.p1?.started.c?.tasks).toHaveLength(2000);
    expect(big.projects.size).toBe(1);
  }, 60000);

  it("sets hidden marks for the named person only and keeps the others", async () => {
    const store = await open();
    await run(store.set(SERVER, input({ everyone: picked("chat", []) }), world, false));
    await run(store.addStarted(SERVER, "p1", ["b", "c"], "t4"));
    await run(
      store.set(
        SERVER,
        input({ revision: 1, everyone: picked("chat", []), hiddenStarted: [{ memberId: "c", hidden: ["t4", "t9"] }] }),
        world,
        false,
      ),
    );
    const started = store.get(SERVER).projects.p1?.started;
    expect(started?.c?.hidden).toEqual(["t4"]);
    expect(started?.b?.hidden).toEqual([]);
    await run(store.set(SERVER, input({ revision: 2, everyone: picked("view", []) }), world, false));
    expect(store.get(SERVER).projects.p1?.started.c?.hidden).toEqual(["t4"]);
  });

  it("drops the started record when the last deciding entry goes", async () => {
    const store = await open();
    await run(store.set(SERVER, input({ members: [{ memberId: "b", ...picked("chat", ["t1"]) }] }), world, false));
    await run(store.addStarted(SERVER, "p1", ["b"], "t4"));
    await run(store.set(SERVER, input({ revision: 1 }), world, false));
    expect(store.get(SERVER).projects.p1?.started ?? {}).toEqual({});
  });

  it("leave removes only the own entry", async () => {
    const store = await open();
    await run(
      store.set(
        SERVER,
        input({ everyone: picked("view", []), members: [{ memberId: "b", level: "view", chats: { all: true } }] }),
        world,
        false,
      ),
    );
    const none = await run(store.leave(SERVER, "p1", "c", world));
    expect(refusedKey(none)).toBe("error.project.sharingNotShared");
    await run(store.leave(SERVER, "p1", "b", world));
    const state = store.get(SERVER);
    expect(state.projects.p1?.members).toEqual({});
    expect(state.projects.p1?.everyone?.level).toBe("view");
    expect(state.revision).toBe(2);
  });

  it("prunes a person who left and a deleted thread without a new revision", async () => {
    const store = await open();
    await run(
      store.set(
        SERVER,
        input({
          members: [
            { memberId: "b", ...picked("view", ["t1", "t2"]) },
            { memberId: "c", level: "view", chats: { all: true } },
          ],
        }),
        world,
        false,
      ),
    );
    await run(store.removeMember(SERVER, "c"));
    await run(
      store.prune(SERVER, {
        ...world,
        projects: new Map([["p1", { agentIds: new Set(["g1"]), taskIds: new Set(["t2"]) }]]),
      }),
    );
    const state = store.get(SERVER);
    expect(Object.keys(state.projects.p1?.members ?? {})).toEqual(["b"]);
    expect(state.projects.p1?.members.b?.chats).toEqual({ all: false, main: [], tasks: ["t2"] });
    expect(state.revision).toBe(1);
  });

  it("drops a project that does not exist", async () => {
    const store = await open();
    await run(
      store.set(SERVER, input({ members: [{ memberId: "b", level: "view", chats: { all: true } }] }), world, false),
    );
    await run(store.removeProject(SERVER, "p1"));
    expect(store.get(SERVER).projects).toEqual({});
  });

  it("treats a damaged file as closed and does not write it on a chat start", async () => {
    await writeFile(path, "{not json");
    const store = await open();
    expect(store.damaged).toBe(true);
    expect(store.view(SERVER)).toBe("damaged");
    const started = await run(store.addStarted(SERVER, "p1", ["b"], "t5"));
    expect(started._tag).toBe("Failure");
    expect(await readFile(path, "utf8")).toBe("{not json");
    await run(store.set(SERVER, input(), world, false));
    expect(store.damaged).toBe(false);
  });

  it("closes a file with a wrong shape", async () => {
    await writeFile(
      path,
      JSON.stringify({
        version: 1,
        servers: { srv: { revision: 1, projects: { p1: { members: { b: { level: "root" } } } } } },
      }),
    );
    const store = await open();
    expect(store.damaged).toBe(true);
  });

  it("starts empty when the file is missing", async () => {
    const store = await open();
    expect(store.damaged).toBe(false);
    expect(store.get(SERVER)).toEqual({ revision: 0, projects: {} });
  });
});
