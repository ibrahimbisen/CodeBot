// biome-ignore-all lint/plugin: the replies of the routes are read as loose JSON in this check.
// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the fakes stand in for the project service, the request and the response.
import { mkdtemp, rm } from "node:fs/promises";
import type { IncomingMessage, ServerResponse } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Readable } from "node:stream";
import type {
  ProjectActivity,
  ProjectChat,
  ProjectSummary,
  StartProjectChatInput,
  TeamMemberSummary,
  TeamRole,
} from "@codebot/contracts/ipc";
import { Effect } from "effect";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { ProjectChatReadable, ProjectOperations } from "../../backend/projects/project-operations";
import { LocalProjectSharing, ProjectSharingHost } from "../project-share-access";
import { ProjectShareStore } from "../project-share-store";
import { HttpError } from "./http-error";
import type { TeamApiRequestContext } from "./request-context";
import { routeExplorer } from "./route-explorer";
import { routeProjects } from "./route-projects";

const PROJECTS = "projects-v1";
const SHARING = "project-sharing-v1";

function member(id: string, role: TeamRole = "member", name = id): TeamMemberSummary {
  return { id, username: id, email: null, name, role, createdAt: "2026-01-01T00:00:00Z", disabled: false };
}

const MEMBERS = [member("own", "owner"), member("adm", "admin"), member("pown"), member("b"), member("c"), member("x")];

function summary(id: string, ownerId: string | null, agentIds: string[], accessLevel: ProjectSummary["accessLevel"]) {
  return {
    id,
    name: `Project ${id}`,
    color: null,
    mainFolder: "/work",
    additionalFolders: [],
    accessLevel,
    defaultRuntime: null,
    replyRule: null,
    instructions: "",
    agentIds,
    ownerId,
    createdAt: "2026-01-01T00:00:00Z",
    updatedAt: "2026-01-01T00:00:00Z",
    archivedAt: null,
  } satisfies ProjectSummary;
}

const CHATS = [
  { agentId: "g1", taskId: "t1", title: "Plan", updatedAt: "2026-01-03", archived: false, origin: "user" as const },
  { agentId: "g1", taskId: "t2", title: "Secret", updatedAt: "2026-01-02", archived: false, origin: "user" as const },
  {
    agentId: "g2",
    taskId: "t3",
    title: "Other agent",
    updatedAt: "2026-01-01",
    archived: false,
    origin: "agent" as const,
  },
];

function chatOf(agentId: string, taskId: string): ProjectChat {
  return {
    projectId: "p1",
    agentId,
    taskId,
    threadId: `thread-${taskId}`,
    title: taskId,
    state: "idle",
    activity: "idle",
    hold: null,
    error: null,
    unreadCount: 0,
    archived: false,
    pinned: false,
    runtime: null,
    createdAt: "2026-01-01",
    updatedAt: "2026-01-01",
  } as ProjectChat;
}

interface Rig {
  folder: string;
  store: ProjectShareStore;
  host: ProjectSharingHost;
  calls: string[];
  projects: ProjectSummary[];
  call(as: string, path: string, input: unknown, capabilities?: string[]): Promise<{ status: number; body: unknown }>;
  explorer(
    as: string,
    path: string,
    input: unknown,
    capabilities?: string[],
  ): Promise<{ status: number; body: unknown }>;
}

async function rig(accessLevel: ProjectSummary["accessLevel"] = "strict"): Promise<Rig> {
  const folder = await mkdtemp(join(tmpdir(), "project-sharing-routes-"));
  const store = new ProjectShareStore(join(folder, "shares.json"));
  await Effect.runPromise(store.load());
  const projects = [summary("p1", "pown", ["g1", "g2"], accessLevel), summary("p2", null, ["g9"], "strict")];
  const calls: string[] = [];
  const operations = {
    list: () => projects,
    find: (id: string) => projects.find((project) => project.id === id) ?? null,
    subscribe: () => () => {},
    chatRefs: (id: string) => (id === "p1" ? CHATS : []),
    get: (id: string) =>
      Effect.succeed({
        project: projects.find((project) => project.id === id),
        agents: [
          { id: "g1", projectId: "p1", chatCount: 2 },
          { id: "g2", projectId: "p1", chatCount: 1 },
        ],
        folders: [],
      }),
    update: (input: { projectId: string }) => {
      calls.push(`update:${Object.keys(input).sort().join(",")}`);
      return Effect.succeed({ project: projects[0], agents: [], folders: [] });
    },
    listChats: (_input: unknown, readable?: ProjectChatReadable) => ({
      chats: CHATS.filter((chat) => !readable || readable(chat.agentId, chat.taskId)).map((chat) =>
        chatOf(chat.agentId, chat.taskId),
      ),
      nextCursor: null,
    }),
    getChat: (input: { agentId: string; taskId: string }) => chatOf(input.agentId, input.taskId),
    searchChats: (_input: unknown, readable?: ProjectChatReadable) => ({
      matches: CHATS.filter((chat) => !readable || readable(chat.agentId, chat.taskId)).map((chat) => ({
        chat: chatOf(chat.agentId, chat.taskId),
        kind: "title",
        messageId: null,
        excerpt: chat.title,
        createdAt: "2026-01-01",
      })),
      nextCursor: null,
    }),
    startChat: (input: StartProjectChatInput) => {
      calls.push(`start:${input.agentId}`);
      return Effect.succeed(chatOf(input.agentId, "t-new"));
    },
    setChatPinned: (input: { agentId: string; taskId: string }) => {
      calls.push(`pin:${input.taskId}`);
      return chatOf(input.agentId, input.taskId);
    },
    archive: (id: string) => {
      calls.push(`archive:${id}`);
      return Effect.succeed(projects[0]);
    },
    listActivity: (): ProjectActivity[] => [
      { projectId: "p1", state: "working", working: 1, needsInput: 0, error: 0, done: 0 },
      { projectId: "p2", state: "idle", working: 0, needsInput: 0, error: 0, done: 0 },
    ],
  } as unknown as ProjectOperations;
  const host = new ProjectSharingHost({
    store,
    projects: operations,
    team: { getIdentity: () => ({ serverId: "srv" }), listMembers: () => MEMBERS },
    agentAccess: { levels: () => ({ revision: 0, everyone: {}, roles: [] }) },
    agents: () => [
      { id: "g1", access: "workspace" },
      { id: "g2", access: "workspace" },
    ],
    isLockEnforced: () => true,
    autoApprove: () => false,
    remoteScreenAllMembers: () => false,
  });
  const run = async (
    handler: (context: TeamApiRequestContext) => Promise<unknown>,
    as: string,
    path: string,
    input: unknown,
    capabilities: string[],
  ) => {
    const found = MEMBERS.find((candidate) => candidate.id === as);
    if (!found) throw new Error("Unknown test member.");
    const request = Object.assign(Readable.from([Buffer.from(JSON.stringify({ input }))]), {
      method: "POST",
      url: path,
      headers: { "codebot-protocol-version": "10", "codebot-capabilities": capabilities.join(",") },
    }) as unknown as IncomingMessage;
    let answer: { status: number; body: unknown } = { status: 0, body: null };
    const context = {
      request,
      response: {} as ServerResponse,
      method: "POST",
      url: new URL(path, "http://host"),
      protocol: 10,
      capabilities: new Set(capabilities),
      member: found,
      token: "token",
      sessionId: "session",
      sessionExpiresAt: "2030-01-01T00:00:00Z",
      fromChrome: false,
      agentLevel: () => "none",
      claimAgents: async () => {},
      json: (status: number, body: object | null) => {
        answer = { status, body };
        return "handled";
      },
      empty: (status: number) => {
        answer = { status, body: null };
        return "handled";
      },
    } as TeamApiRequestContext;
    try {
      await handler(context);
    } catch (error) {
      if (error instanceof HttpError) return { status: error.status, body: error.message };
      throw error;
    }
    return answer;
  };
  const explorerStub = {
    files: { roots: async () => ({ roots: [] }), write: async () => ({}), list: async () => ({ entries: [] }) },
    git: {},
  } as unknown as Parameters<typeof routeExplorer>[1];
  return {
    folder,
    store,
    host,
    calls,
    projects,
    call: (as, path, input, capabilities = [PROJECTS, SHARING]) =>
      run((context) => routeProjects(context, operations, undefined, host), as, path, input, capabilities),
    explorer: (as, path, input, capabilities = [PROJECTS, SHARING, "explorer-v1"]) =>
      run((context) => routeExplorer(context, explorerStub, operations, host), as, path, input, capabilities),
  };
}

const share = (patch: Record<string, unknown> = {}) => ({
  projectId: "p1",
  revision: 0,
  everyone: null,
  members: [],
  ...patch,
});
const picked = (level: string, tasks: string[], main: string[] = []) => ({
  level,
  chats: { all: false, main, tasks },
});

let current: Rig;
beforeEach(async () => {
  current = await rig();
});
afterEach(async () => {
  current.host.stop();
  await rm(current.folder, { recursive: true, force: true });
});

function field(value: unknown, key: string): unknown {
  return typeof value === "object" && value !== null ? Reflect.get(value, key) : undefined;
}

describe("project sharing routes", () => {
  it("shows a project that nobody shared only to its owner and the admins", async () => {
    const { call } = current;
    expect(field((await call("x", "/v1/projects/list", {})).body, "length")).toBe(0);
    expect(field((await call("pown", "/v1/projects/list", {})).body, "length")).toBe(1);
    expect(field((await call("adm", "/v1/projects/list", {})).body, "length")).toBe(2);
    expect((await call("x", "/v1/projects/get", "p1")).status).toBe(403);
    expect((await call("x", "/v1/projects/chats/list", { projectId: "p1" })).status).toBe(403);
  });

  it("lets only the project owner and admins read and change the shares", async () => {
    const { call } = current;
    expect((await call("pown", "/v1/projects/sharing/get", { projectId: "p1" })).status).toBe(200);
    expect((await call("adm", "/v1/projects/sharing/get", { projectId: "p1" })).status).toBe(200);
    expect((await call("b", "/v1/projects/sharing/get", { projectId: "p1" })).status).toBe(403);
    expect((await call("b", "/v1/projects/sharing/set", share())).status).toBe(403);
    expect((await call("b", "/v1/projects/sharing/chats", { projectId: "p1" })).status).toBe(403);
  });

  it("answers server-too-old to the sharing routes without the capability", async () => {
    const { call } = current;
    expect((await call("pown", "/v1/projects/sharing/get", { projectId: "p1" }, [PROJECTS])).status).toBe(400);
    expect((await call("pown", "/v1/projects/sharing/chats", { projectId: "p1" }, [PROJECTS])).status).toBe(400);
  });

  it("shows a picked share only the picked chats, on every project route", async () => {
    const { call } = current;
    const saved = await call(
      "pown",
      "/v1/projects/sharing/set",
      share({ members: [{ memberId: "b", ...picked("view", ["t1"]) }] }),
    );
    expect(saved.status).toBe(200);
    expect(field(saved.body, "revision")).toBe(1);
    const list = await call("b", "/v1/projects/list", {});
    expect(field(list.body, "length")).toBe(1);
    const sharing = field(Reflect.get(list.body as object, "0"), "sharing");
    expect(sharing).toMatchObject({ myLevel: "view", shared: true, chats: "picked", ownerName: "pown" });
    const detail = await call("b", "/v1/projects/get", "p1");
    const agents = field(detail.body, "agents") as Array<{ id: string; chatCount: number; mainChatShared: boolean }>;
    expect(agents.map((agent) => [agent.id, agent.chatCount, agent.mainChatShared])).toEqual([
      ["g1", 1, false],
      ["g2", 0, false],
    ]);
    const chats = await call("b", "/v1/projects/chats/list", { projectId: "p1" });
    expect((field(chats.body, "chats") as Array<{ taskId: string }>).map((chat) => chat.taskId)).toEqual(["t1"]);
    expect((await call("b", "/v1/projects/chats/get", { agentId: "g1", taskId: "t1" })).status).toBe(200);
    const hidden = await call("b", "/v1/projects/chats/get", { agentId: "g1", taskId: "t2" });
    expect(hidden.status).toBe(404);
    const search = await call("b", "/v1/projects/chats/search", { query: "a" });
    expect((field(search.body, "matches") as unknown[]).length).toBe(1);
    const activity = await call("b", "/v1/projects/activity", {});
    expect(activity.body).toEqual([]);
  });

  it("shows a share for all chats everything, and an old client nothing", async () => {
    const { call } = current;
    await call(
      "pown",
      "/v1/projects/sharing/set",
      share({ members: [{ memberId: "b", level: "view", chats: { all: true } }] }),
    );
    const chats = await call("b", "/v1/projects/chats/list", { projectId: "p1" });
    expect((field(chats.body, "chats") as unknown[]).length).toBe(3);
    const activity = await call("b", "/v1/projects/activity", {});
    expect((activity.body as Array<{ projectId: string }>).map((row) => row.projectId)).toEqual(["p1"]);
    expect(field((await call("b", "/v1/projects/list", {}, [PROJECTS])).body, "length")).toBe(0);
    expect((await call("b", "/v1/projects/get", "p1", [PROJECTS])).status).toBe(403);
  });

  it("keeps view, chat and manage apart", async () => {
    const { call, calls } = current;
    await call(
      "pown",
      "/v1/projects/sharing/set",
      share({
        members: [
          { memberId: "b", level: "view", chats: { all: true } },
          { memberId: "c", level: "chat", chats: { all: true } },
          { memberId: "x", level: "manage", chats: { all: true } },
        ],
      }),
    );
    const pin = { agentId: "g1", taskId: "t1", pinned: true };
    expect((await call("b", "/v1/projects/chats/pin", pin)).status).toBe(403);
    expect((await call("b", "/v1/projects/chats/start", { projectId: "p1", agentId: "g1", text: "hi" })).status).toBe(
      403,
    );
    expect((await call("c", "/v1/projects/chats/pin", pin)).status).toBe(200);
    expect((await call("c", "/v1/projects/chats/start", { projectId: "p1", agentId: "g1", text: "hi" })).status).toBe(
      200,
    );
    expect((await call("c", "/v1/projects/update", { projectId: "p1", name: "N" })).status).toBe(403);
    expect((await call("x", "/v1/projects/update", { projectId: "p1", name: "N", instructions: "I" })).status).toBe(
      200,
    );
    expect((await call("x", "/v1/projects/update", { projectId: "p1", mainFolder: "/etc" })).status).toBe(403);
    expect((await call("x", "/v1/projects/archive", "p1")).status).toBe(403);
    expect((await call("c", "/v1/projects/archive", "p1")).status).toBe(403);
    expect(calls).toContain("update:instructions,name,projectId");
    expect(calls.filter((entry) => entry.startsWith("archive"))).toEqual([]);
    expect((await call("pown", "/v1/projects/archive", "p1")).status).toBe(200);
  });

  it("records a chat that a picked sharee starts and refuses a chat on a missing share", async () => {
    const { call, store } = current;
    await call("pown", "/v1/projects/sharing/set", share({ members: [{ memberId: "b", ...picked("chat", ["t1"]) }] }));
    const started = await call("b", "/v1/projects/chats/start", { projectId: "p1", agentId: "g1", text: "hi" });
    expect(started.status).toBe(200);
    const state = store.get("srv");
    expect(state.revision).toBe(1);
    expect(state.projects.p1?.started.b?.tasks).toEqual(["t-new"]);
    expect((await call("x", "/v1/projects/chats/start", { projectId: "p1", agentId: "g1", text: "hi" })).status).toBe(
      403,
    );
  });

  it("refuses a stale save, manage with a pick, and an unknown member or chat", async () => {
    const { call } = current;
    await call(
      "pown",
      "/v1/projects/sharing/set",
      share({ members: [{ memberId: "b", level: "view", chats: { all: true } }] }),
    );
    expect((await call("pown", "/v1/projects/sharing/set", share({ revision: 0 }))).status).toBe(409);
    const manage = await call(
      "pown",
      "/v1/projects/sharing/set",
      share({ revision: 1, members: [{ memberId: "b", ...picked("manage", ["t1"]) }] }),
    );
    expect(manage.status).toBe(400);
    expect(String(manage.body)).toContain("sees all its chats");
    expect(
      (
        await call(
          "pown",
          "/v1/projects/sharing/set",
          share({ revision: 1, members: [{ memberId: "adm", level: "view", chats: { all: true } }] }),
        )
      ).status,
    ).toBe(400);
    expect(
      (await call("pown", "/v1/projects/sharing/set", share({ revision: 1, everyone: picked("view", ["nope"]) })))
        .status,
    ).toBe(400);
  });

  it("asks for trust before a chat share on a project with an open lock", async () => {
    current.host.stop();
    await rm(current.folder, { recursive: true, force: true });
    current = await rig("open");
    const { call } = current;
    const body = share({ members: [{ memberId: "b", level: "chat", chats: { all: true } }] });
    const refused = await call("pown", "/v1/projects/sharing/set", body);
    expect(refused.status).toBe(400);
    expect(String(refused.body)).toContain("trust");
    const saved = await call("pown", "/v1/projects/sharing/set", { ...body, trustFullAccess: true });
    expect(saved.status).toBe(200);
    expect(field(saved.body, "trustedFullAccess")).toBe(true);
    const viewOnly = await call(
      "pown",
      "/v1/projects/sharing/set",
      share({ revision: 1, members: [{ memberId: "b", level: "view", chats: { all: true } }] }),
    );
    expect(field(viewOnly.body, "trustedFullAccess")).toBe(false);
  });

  it("lets a person leave an own entry only", async () => {
    const { call } = current;
    await call(
      "pown",
      "/v1/projects/sharing/set",
      share({ everyone: picked("view", ["t1"]), members: [{ memberId: "b", level: "view", chats: { all: true } }] }),
    );
    expect((await call("c", "/v1/projects/sharing/leave", { projectId: "p1" })).status).toBe(400);
    expect((await call("b", "/v1/projects/sharing/leave", { projectId: "p1" })).status).toBe(200);
    const list = await call("b", "/v1/projects/list", {});
    expect(field(Reflect.get(list.body as object, "0"), "sharing")).toMatchObject({ chats: "picked" });
  });

  it("lists main chats and threads for the chat page, with who started a thread", async () => {
    const { call } = current;
    await call("pown", "/v1/projects/sharing/set", share({ members: [{ memberId: "b", ...picked("chat", []) }] }));
    await call("b", "/v1/projects/chats/start", { projectId: "p1", agentId: "g1", text: "hi" });
    const page = await call("pown", "/v1/projects/sharing/chats", { projectId: "p1" });
    const rows = field(page.body, "chats") as Array<{
      agentId: string;
      taskId: string | null;
      origin: string;
      startedBy: string[];
    }>;
    expect(rows.map((row) => `${row.agentId}:${row.taskId}`)).toEqual([
      "g1:null",
      "g1:t1",
      "g1:t2",
      "g2:null",
      "g2:t3",
    ]);
    expect(rows[0]?.origin).toBe("main");
    expect(field(page.body, "total")).toBe(5);
    expect((await call("pown", "/v1/projects/sharing/chats", { projectId: "p1", cursor: "!!" })).status).toBe(400);
  });

  it("lets the person at the host share a project as the server owner", async () => {
    const local = new LocalProjectSharing(current.host, () => ({ id: "own", role: "owner" }));
    const before = await local.getSharing("p1");
    const saved = await local.setSharing({
      projectId: "p1",
      revision: before.revision,
      everyone: null,
      members: [{ memberId: "b", level: "view", chats: { all: true } }],
    });
    expect(saved.revision).toBe(1);
    expect((await local.listShareChats({ projectId: "p1" })).total).toBe(5);
    await local.leave("p1").then(
      () => {
        throw new Error("The owner has no entry to leave.");
      },
      (error: Error) => expect(error.message).toContain("cannot leave"),
    );
  });

  it("opens the file tree by project level", async () => {
    const { call, explorer } = current;
    await call(
      "pown",
      "/v1/projects/sharing/set",
      share({
        members: [
          { memberId: "b", ...picked("view", []) },
          { memberId: "c", level: "manage", chats: { all: true } },
        ],
      }),
    );
    const scope = { agentId: "g1" };
    expect((await explorer("b", "/v1/explorer/roots", scope)).status).toBe(200);
    expect((await explorer("b", "/v1/explorer/write", { scope, path: "a.txt", content: "x" })).status).toBe(403);
    expect((await explorer("c", "/v1/explorer/write", { scope, path: "a.txt", content: "x" })).status).not.toBe(403);
    expect((await explorer("x", "/v1/explorer/roots", scope)).status).toBe(403);
    expect((await explorer("b", "/v1/explorer/roots", scope, [PROJECTS, "explorer-v1"])).status).toBe(403);
  });
});
