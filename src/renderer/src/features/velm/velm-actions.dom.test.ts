import type { AppInfo, ChatWindowTarget } from "@codebot/contracts/ipc";
import { createSignal } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useVelmActions } from "./velm-actions";
import type { VelmBoard } from "./velm-embed-protocol";
import type { VelmHost, VelmHostStatus, VelmPort } from "./velm-port";
import { listenToVelmHost, takeVelmBoardRequest, velmHostStatus } from "./velm-requests";

const MAC: AppInfo = { name: "CodeBot", version: "1.0.0", platform: "darwin", variant: "production" };
const LINUX: AppInfo = { ...MAC, platform: "linux" };
const stops: (() => void)[] = [];

function fakePort(status: VelmHostStatus) {
  const openBoard = vi.fn(async (id: string): Promise<VelmBoard> => ({ id, title: "Plan" }));
  const newBoard = vi.fn(
    async (title: string | null): Promise<VelmBoard> => ({ id: "new-1", title: title ?? "Untitled" }),
  );
  const host: VelmHost = {
    status: async () => status,
    connect: async () => ({ apiBase: "http://127.0.0.1:41234", token: "k".repeat(64), generation: 1 }),
    restart: async () => status,
    onStatus: () => () => undefined,
    openBoard,
    newBoard,
    onOpenRequest: () => () => undefined,
    takePendingOpen: async () => null,
    onFlushRequest: () => () => undefined,
    flushDone: async () => undefined,
  };
  const port: VelmPort = {
    host,
    openUrl: async () => undefined,
    readStage: async () => true,
    probeGpu: async () => "yes",
  };
  return { port, host, openBoard, newBoard };
}

async function actionsFor(status: VelmHostStatus, info: AppInfo = MAC, chatWindow: ChatWindowTarget | null = null) {
  for (const stop of stops.splice(0)) stop();
  const velm = fakePort(status);
  stops.push(listenToVelmHost(velm.host, () => undefined));
  await vi.waitFor(() => expect(velmHostStatus()).toEqual(status));
  const openVelm = vi.fn();
  const fail = vi.fn();
  const actions = useVelmActions({
    port: velm.port,
    platform: { appInfo: createSignal<AppInfo | null>(info)[0], chatWindow, landingPreview: false },
    openVelm,
    fail,
  });
  return { ...velm, actions, openVelm, fail };
}

afterEach(() => {
  for (const stop of stops.splice(0)) stop();
  takeVelmBoardRequest();
});

describe("Velm actions for the rest of the app", () => {
  it("opens a board through velmd and shows it in the Velm tab", async () => {
    const velm = await actionsFor({ state: "running", generation: 1 });
    const source = document.createElement("div");

    await expect(velm.actions.openBoard("b1", source)).resolves.toEqual({ id: "b1", title: "Plan" });

    expect(velm.openBoard).toHaveBeenCalledWith("b1");
    expect(velm.openVelm).toHaveBeenCalledWith(source);
    expect(takeVelmBoardRequest()).toBe("b1");
  });

  it("makes a board and opens it", async () => {
    const velm = await actionsFor({ state: "stopped" });

    await expect(velm.actions.newBoard("Roadmap")).resolves.toEqual({ id: "new-1", title: "Roadmap" });
    await velm.actions.newBoard();

    expect(velm.newBoard).toHaveBeenNthCalledWith(1, "Roadmap");
    expect(velm.newBoard).toHaveBeenNthCalledWith(2, null);
    expect(velm.openVelm).toHaveBeenCalledWith(null);
    expect(takeVelmBoardRequest()).toBe("new-1");
  });

  it("reports a board that velmd could not open", async () => {
    const velm = await actionsFor({ state: "running", generation: 1 });
    const refusal = new Error("No such board");
    velm.openBoard.mockRejectedValueOnce(refusal);

    await expect(velm.actions.openBoard("gone")).resolves.toBeNull();

    expect(velm.fail).toHaveBeenCalledWith("velm.openBoardFailed", refusal);
    expect(velm.openVelm).not.toHaveBeenCalled();
    expect(takeVelmBoardRequest()).toBeNull();
  });

  it.each([
    ["the Velm flag is off", { state: "disabled" }, MAC, null],
    ["on Linux", { state: "running", generation: 1 }, LINUX, null],
    ["in a chat window", { state: "running", generation: 1 }, MAC, { serverId: "s1", agentId: "a1" }],
  ] satisfies [string, VelmHostStatus, AppInfo, ChatWindowTarget | null][])(
    "does nothing when %s",
    async (_case, status, info, chatWindow) => {
      const velm = await actionsFor(status, info, chatWindow);

      expect(velm.actions.available()).toBe(false);
      await expect(velm.actions.openBoard("b1")).resolves.toBeNull();
      velm.actions.open(null);
      expect(velm.openBoard).not.toHaveBeenCalled();
      expect(velm.openVelm).not.toHaveBeenCalled();
    },
  );
});
