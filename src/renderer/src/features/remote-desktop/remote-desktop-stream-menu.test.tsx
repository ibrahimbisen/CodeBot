import type { RemoteDesktopSession } from "@codebot/contracts/ipc";
import { RemoteDesktopWorkspace } from "@codebot/ui/features/remote-desktop/RemoteDesktopWorkspace";
import { DEFAULT_REMOTE_STREAM_SETTINGS } from "@codebot/ui/features/remote-desktop/remote-stream-settings";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { STORY_SERVERS } from "../../../stories/fixtures";

const session: RemoteDesktopSession = {
  id: "s1",
  serverId: "srv",
  viewerUrl: "https://viewer.test/screen/abc",
  viewerGrant: "g",
  displays: [],
  selectedDisplayId: null,
  phase: "connected",
  transport: "p2p",
  errorCode: null,
  message: null,
  createdAt: "2026-12-20T10:00:00.000Z",
  grantExpiresAt: "2026-12-20T10:01:00.000Z",
};

describe("the stream settings menu", () => {
  it("opens inside the remote desktop layer, so it is not drawn under it", async () => {
    const base = STORY_SERVERS.find((item) => item.kind === "remote");
    if (!base) throw new Error("no remote server fixture");
    const server = { ...base, id: "srv", state: "online" as const, remoteDesktopAvailable: true };
    render(() => (
      <RemoteDesktopWorkspace
        visible
        platform="darwin"
        server={server}
        session={session}
        connecting={false}
        connectionError={null}
        connectionErrorCode={null}
        onHide={vi.fn()}
        onRetry={vi.fn(async () => undefined)}
        onSelectDisplay={vi.fn(async () => undefined)}
        onDisconnect={vi.fn(async () => undefined)}
        streamSettings={DEFAULT_REMOTE_STREAM_SETTINGS}
        onStreamSettingsChange={vi.fn()}
      />
    ));
    const button = screen.getByRole("button", { name: "Stream settings" });
    fireEvent.pointerDown(button, { button: 0, pointerType: "mouse" });
    fireEvent.click(button);
    flush();
    const menu = await screen.findByRole("menu");
    const workspace = screen.getByRole("main");
    expect(workspace.contains(menu)).toBe(true);
    const quality = screen.getByRole("menuitem", { name: /Quality/ });
    quality.focus();
    fireEvent.keyDown(quality, { key: "ArrowRight" });
    fireEvent.click(quality);
    flush();
    await vi.waitFor(() => {
      const all = document.querySelectorAll("[role=menu]");
      expect(all.length).toBe(2);
    });
    const sub = document.querySelector("[role=menu][aria-label=Quality]");
    if (!(sub instanceof HTMLElement)) throw new Error("no Quality submenu");
    expect(workspace.contains(sub)).toBe(true);
    fireEvent.keyDown(sub, { key: "Escape" });
    fireEvent.keyDown(menu, { key: "Escape" });
    flush();
    await vi.waitFor(() => expect(document.querySelector("[role=menu]")).toBeNull());
  });
});
