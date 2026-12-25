import type { RemoteDesktopSession } from "@codebot/contracts/ipc";
import { RemoteDesktopWorkspace } from "@codebot/ui/features/remote-desktop/RemoteDesktopWorkspace";
import { DEFAULT_REMOTE_STREAM_SETTINGS } from "@codebot/ui/features/remote-desktop/remote-stream-settings";
import { render } from "@solidjs/testing-library";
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

describe("a copy of the remote computer that the viewer may not write", () => {
  it("is written by the window only while the viewer has the keyboard, and is then confirmed", async () => {
    const writeText = vi.fn(async () => undefined);
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    const base = STORY_SERVERS.find((item) => item.kind === "remote");
    if (!base) throw new Error("no remote server fixture");
    const server = { ...base, id: "srv", state: "online" as const, remoteDesktopAvailable: true };
    const { container } = render(() => (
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
    const frame = container.ownerDocument.querySelector("iframe");
    if (!frame?.contentWindow) throw new Error("no viewer frame");
    const viewer = frame.contentWindow;
    const confirmed = vi.spyOn(viewer, "postMessage").mockImplementation(() => undefined);
    const copy = (text: string) =>
      window.dispatchEvent(
        new MessageEvent("message", {
          data: { source: "codebot-moonlight", type: "viewer-copied", sessionId: "s1", text },
          origin: "https://viewer.test",
          source: viewer,
        }),
      );

    frame.blur();
    copy("not now");
    frame.focus();
    copy("from the host");

    await vi.waitFor(() =>
      expect(confirmed).toHaveBeenCalledWith(
        { source: "codebot-remote-desktop", type: "copy-written", text: "from the host" },
        "https://viewer.test",
      ),
    );
    expect(writeText.mock.calls).toEqual([["from the host"]]);
    vi.unstubAllGlobals();
  });
});
