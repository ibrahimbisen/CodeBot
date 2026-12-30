// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the page double holds only the dev server calls.
import type { CodeBotDesktopApi, DevServer } from "@codebot/contracts/ipc";
import { cleanup, render, screen, waitFor } from "@solidjs/testing-library";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DevServersChip } from "./DevServersChip";
import { openRemoteDevServer } from "./dev-servers-store";

const site: DevServer = {
  id: "dev-1",
  name: "Site",
  command: "bun run dev",
  cwd: "/shop",
  status: "running",
  pid: 7,
  ports: [5173],
  startedAt: 1,
  exitCode: null,
  agentId: null,
  scriptId: null,
  path: "/plan/",
};
const original = window.codebot;
const local = { list: vi.fn(async () => [{ ...site, name: "Local site" }]), onChanged: vi.fn(), onOutput: vi.fn() };
const remoteTools = {
  listDevServers: vi.fn(async (_serverId: string) => ({ servers: [site] })),
  stopDevServer: vi.fn(async (_input: { id: string }, _serverId: string) => ({ ...site, status: "stopped" })),
  openDevServer: vi.fn(async (_input: unknown, _serverId: string) => ({ tabId: "tab" })),
  devServerLogs: vi.fn(async ({ id }: { id: string }) => ({ id, text: "server output" })),
  getScripts: vi.fn(async () => ({ scripts: [], setupScriptId: null, runSetupOnNewChat: false })),
};

beforeEach(() => {
  window.codebot = { ...original, devServers: local, remoteTools } as unknown as CodeBotDesktopApi;
});

afterEach(() => {
  cleanup();
  window.codebot = original;
});

it("lists, opens and stops the dev servers of the server of the chat", async () => {
  const opened = vi.fn(async (server: DevServer, port: number) =>
    openRemoteDevServer("studio", server.id, port, { id: "builder", threadId: "thread" }),
  );
  render(() => (
    <DevServersChip scope={"studio\u0000project\u0000shop"} folder="/shop" agentId="builder" onOpenPage={opened} />
  ));
  const chip = await screen.findByRole("button", { name: /Site/u });
  expect(local.list).not.toHaveBeenCalled();
  chip.click();
  (await screen.findByRole("button", { name: /localhost:5173\/plan\// })).click();
  await waitFor(() =>
    expect(remoteTools.openDevServer).toHaveBeenCalledWith(
      { id: "dev-1", port: 5173, agentId: "builder", threadId: "thread" },
      "studio",
    ),
  );
  (await screen.findByRole("button", { name: /output/iu })).click();
  await screen.findByText("server output");
  (await screen.findByRole("button", { name: /stop/iu })).click();
  await waitFor(() => expect(remoteTools.stopDevServer).toHaveBeenCalledWith({ id: "dev-1" }, "studio"));
});
