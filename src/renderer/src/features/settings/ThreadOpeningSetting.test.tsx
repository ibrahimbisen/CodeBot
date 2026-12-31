import type { AgentThreadOpeningSettings } from "@codebot/contracts/ipc";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const LABEL = "Agents may open threads";

const mocks = vi.hoisted(() => ({
  server: vi.fn(),
  getThreadOpening: vi.fn(),
  setThreadOpening: vi.fn(),
  error: vi.fn(),
}));

vi.mock("../servers/servers-context", () => ({ useServers: () => ({ activeServer: mocks.server }) }));
vi.mock("./settings-port", () => ({
  settingsPort: () => ({
    replies: { getThreadOpening: mocks.getThreadOpening, setThreadOpening: mocks.setThreadOpening },
  }),
}));
vi.mock("@codebot/ui", async (original) => ({
  ...(await original<typeof import("@codebot/ui")>()),
  toast: { error: mocks.error },
}));

import { ThreadOpeningSetting } from "./ThreadOpeningSetting";

const LOCAL = { id: "local", kind: "local", state: "online" };

function remote(role: string, capabilities: string[]) {
  return { id: "team", kind: "remote", state: "online", role, compatibility: { capabilities } };
}

async function choice() {
  return await screen.findByRole("button", { name: new RegExp(LABEL) });
}

async function choose(name: string) {
  const trigger = await choice();
  await waitFor(() => expect(trigger).toBeEnabled());
  fireEvent.keyDown(trigger, { key: "ArrowDown" });
  const option = await screen.findByRole("option", { name });
  fireEvent.pointerDown(option);
  fireEvent.pointerUp(option);
  fireEvent.click(option);
}

describe("ThreadOpeningSetting", () => {
  beforeEach(() => {
    mocks.server.mockReturnValue(LOCAL);
    mocks.getThreadOpening.mockResolvedValue({ opening: "when-asked" });
    mocks.setThreadOpening.mockImplementation(async (change: AgentThreadOpeningSettings) => change);
  });
  afterEach(() => vi.clearAllMocks());

  it("shows the saved choice and saves the other one", async () => {
    render(() => <ThreadOpeningSetting />);
    expect(await choice()).toHaveTextContent("Only when I ask");
    await choose("When they think it helps");
    await waitFor(() => expect(mocks.setThreadOpening).toHaveBeenCalledWith({ opening: "when-helpful" }, "local"));
    await waitFor(async () => expect(await choice()).toHaveTextContent("When they think it helps"));
  });

  it("keeps the old choice and tells the user when the save fails", async () => {
    mocks.setThreadOpening.mockRejectedValue(new Error("offline"));
    render(() => <ThreadOpeningSetting />);
    await choose("When they think it helps");
    await waitFor(() => expect(mocks.error).toHaveBeenCalledTimes(1));
    expect(await choice()).toHaveTextContent("Only when I ask");
  });

  it("is not shown for a server that does not have the setting", () => {
    mocks.server.mockReturnValue(remote("admin", ["working-style-v1"]));
    render(() => <ThreadOpeningSetting />);
    expect(screen.queryByText(LABEL)).toBeNull();
    expect(mocks.getThreadOpening).not.toHaveBeenCalled();
  });

  it("lets a member of a joined server read the choice but not change it", async () => {
    mocks.server.mockReturnValue(remote("member", ["agent-thread-opening-v1"]));
    mocks.getThreadOpening.mockResolvedValue({ opening: "when-helpful" });
    render(() => <ThreadOpeningSetting />);
    await waitFor(async () => expect(await choice()).toHaveTextContent("When they think it helps"));
    expect(await choice()).toBeDisabled();
    expect(mocks.getThreadOpening).toHaveBeenCalledWith("team");
  });
});
