import type { RemoteDesktopSession } from "@codebot/contracts/ipc";
import { RemoteDesktopWorkspace } from "@codebot/ui/features/remote-desktop/RemoteDesktopWorkspace";
import { render, screen } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { STORY_SERVERS } from "../../../stories/fixtures";

const viewerUrl = "https://viewer.test/screen/abc";
const session: RemoteDesktopSession = {
  id: "s1",
  serverId: "srv",
  viewerUrl,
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

function mount(state: "online" | "offline", refusal: () => string | null = () => null) {
  const base = STORY_SERVERS.find((item) => item.kind === "remote");
  if (!base) throw new Error("no remote server fixture");
  const server = { ...base, id: "srv", name: "Test Box", state, remoteDesktopAvailable: true };
  render(() => (
    <RemoteDesktopWorkspace
      visible
      platform="darwin"
      server={server}
      session={refusal() ? undefined : session}
      connecting={false}
      connectionError={refusal()}
      connectionErrorCode={refusal() ? "control_declined" : null}
      onHide={vi.fn()}
      onRetry={vi.fn(async () => undefined)}
      onSelectDisplay={vi.fn(async () => undefined)}
      onDisconnect={vi.fn(async () => undefined)}
    />
  ));
  const frame = screen.getByTitle("Remote desktop");
  if (!(frame instanceof HTMLIFrameElement)) throw new Error("no viewer frame");
  return frame;
}

function tell(frame: HTMLIFrameElement, data: object) {
  window.dispatchEvent(
    new MessageEvent("message", {
      data: { source: "codebot-moonlight", sessionId: "s1", ...data },
      origin: "https://viewer.test",
      source: frame.contentWindow,
    }),
  );
  flush();
}

describe("the notice over the remote desktop", () => {
  it("shows one locked notice with the saved name and hides the viewer page under it", () => {
    const frame = mount("online");
    tell(frame, { type: "viewer-state", state: "connected" });
    tell(frame, { type: "viewer-locked", locked: true });
    expect(screen.getAllByRole("status")).toHaveLength(1);
    expect(screen.getByText("The screen on Test Box is locked")).toBeTruthy();
    expect(frame.getAttribute("aria-hidden")).toBe("true");
    tell(frame, { type: "viewer-locked", locked: false });
    expect(screen.queryByText("The screen on Test Box is locked")).toBeNull();
    expect(frame.getAttribute("aria-hidden")).toBeNull();
  });

  it("shows only the offline notice when the computer is offline and locked", () => {
    const frame = mount("offline");
    tell(frame, { type: "viewer-locked", locked: true });
    expect(screen.queryByText("The screen on Test Box is locked")).toBeNull();
    expect(screen.getAllByRole("status")).toHaveLength(1);
    expect(frame.getAttribute("aria-hidden")).toBe("true");
  });

  it("says why the other computer refuses a new connection, and not that the old picture ended", () => {
    const [refusal, setRefusal] = createSignal<string | null>(null);
    const frame = mount("online", refusal);
    tell(frame, { type: "viewer-state", state: "connected" });
    tell(frame, { type: "viewer-state", state: "error" });
    expect(screen.getByText("Remote control failed. Reconnect and try again.")).toBeTruthy();
    setRefusal("Test Box declined remote control.");
    flush();
    expect(screen.getByText("Test Box declined remote control.")).toBeTruthy();
    expect(screen.queryByText("Remote control failed. Reconnect and try again.")).toBeNull();
  });

  it("offers the owner to allow the lock screen, asks first, and tells the viewer page", () => {
    const frame = mount("online");
    if (!frame.contentWindow) throw new Error("no viewer window");
    const posted = vi.spyOn(frame.contentWindow, "postMessage");
    tell(frame, { type: "viewer-locked", locked: true, detail: "Test Box is locked.", allow: true });
    screen.getByRole("button", { name: "Allow access when locked" }).click();
    flush();
    expect(posted).not.toHaveBeenCalled();
    screen.getByRole("button", { name: "Allow" }).click();
    flush();
    expect(posted).toHaveBeenCalledWith(
      { source: "codebot-remote-desktop", type: "allow-locked-access" },
      "https://viewer.test",
    );
    expect(screen.queryByRole("button", { name: "Allow access when locked" })).toBeNull();
  });

  it("offers nothing when the host does not allow it", () => {
    const frame = mount("online");
    tell(frame, { type: "viewer-locked", locked: true, detail: "Only the owner." });
    expect(screen.queryByRole("button", { name: "Allow access when locked" })).toBeNull();
  });
});
