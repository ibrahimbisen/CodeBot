import type { AgentAccessLevels, ServerSummary } from "@codebot/contracts/ipc";
import { createRoot, createSignal, flush } from "solid-js";
import { afterEach, expect, it } from "vitest";
import { createMemberLevels, deletesAnyMessageOf } from "./message-delete-access";
import { memberAgentLevel, viewOnlyAgent } from "./project-scope";

const JOINED: ServerSummary = {
  notificationsMuted: false,
  notificationsMutedUntil: null,
  notificationLevel: "all",
  id: "studio",
  name: "Studio",
  kind: "remote",
  state: "online",
  apiUrl: null,
  remoteDesktopAvailable: false,
  logoUrl: null,
  role: "member",
  active: true,
};

let dispose: (() => void) | undefined;
afterEach(() => dispose?.());

async function settle(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
  flush();
}

it("reads the own rights of a member, and again after a change", async () => {
  let mine: AgentAccessLevels = { writer: "view", coder: "manage" };
  const read: string[] = [];
  let changed = () => {};
  const [serverId, setServerId] = createSignal<string | null>("studio");
  createRoot((end) => {
    dispose = end;
    createMemberLevels({
      levelsServerId: serverId,
      readLevels: (id) => {
        read.push(id);
        return Promise.resolve({ revision: read.length, mine });
      },
      onLevelsChanged: (_id, listener) => {
        changed = listener;
        return () => {
          changed = () => {};
        };
      },
    });
  });
  flush();
  await settle();
  expect(read).toEqual(["studio"]);
  expect(viewOnlyAgent("writer")).toBe(true);
  expect(deletesAnyMessageOf(JOINED, "coder")).toBe(true);
  expect(deletesAnyMessageOf(JOINED, "writer")).toBe(false);

  mine = { writer: "chat" };
  changed();
  await settle();
  expect(read).toHaveLength(2);
  expect(viewOnlyAgent("writer")).toBe(false);
  expect(deletesAnyMessageOf(JOINED, "coder")).toBe(false);

  setServerId(null);
  await settle();
  expect(memberAgentLevel("writer")).toBeUndefined();
  expect(read).toHaveLength(2);
});

it("lets the owner of this computer delete each message", () => {
  expect(deletesAnyMessageOf(undefined, "coder")).toBe(true);
  expect(deletesAnyMessageOf({ ...JOINED, role: "owner" }, "coder")).toBe(true);
});
