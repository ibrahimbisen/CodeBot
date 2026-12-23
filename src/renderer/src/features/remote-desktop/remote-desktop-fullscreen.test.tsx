import type { RemoteDesktopSession } from "@codebot/contracts/ipc";
import { RemoteDesktopWorkspace } from "@codebot/ui/features/remote-desktop/RemoteDesktopWorkspace";
import type {
  RemoteFullscreenBarItem,
  RemoteFullscreenListeners,
} from "@codebot/ui/features/remote-desktop/remote-fullscreen";
import { render, screen } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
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

function mount(titleBar?: (items: RemoteFullscreenBarItem[]) => void) {
  const base = STORY_SERVERS.find((item) => item.kind === "remote");
  if (!base) throw new Error("no remote server fixture");
  const server = { ...base, id: "srv", name: "Test Box", state: "online" as const, remoteDesktopAvailable: true };
  let listeners: RemoteFullscreenListeners | undefined;
  const open: boolean[] = [];
  const port = {
    shortcut: "⌃⌘F",
    ...(titleBar && { setBar: titleBar }),
    setSession: (value: boolean) => {
      open.push(value);
    },
    setFullscreen: (on: boolean) => listeners?.onChange(on),
    subscribe: (next: RemoteFullscreenListeners) => {
      listeners = next;
      return () => undefined;
    },
  };
  const [current, setCurrent] = createSignal<RemoteDesktopSession | undefined>(session);
  const [visible, setVisible] = createSignal(true);
  const [failure, setFailure] = createSignal<string | null>(null);
  const [mounted, setMounted] = createSignal(true);
  render(() => (
    <>
      {mounted() ? (
        <RemoteDesktopWorkspace
          fullscreen={port}
          visible={visible()}
          platform="darwin"
          server={server}
          session={current()}
          connecting={false}
          connectionError={failure()}
          connectionErrorCode={null}
          onHide={() => setVisible(false)}
          onRetry={vi.fn(async () => undefined)}
          onSelectDisplay={vi.fn(async () => undefined)}
          onDisconnect={async () => {
            setCurrent(undefined);
          }}
        />
      ) : null}
    </>
  ));
  flush();
  return {
    open,
    native: () => listeners,
    setCurrent,
    setFailure,
    setMounted,
  };
}

const enter = () => {
  screen.getByRole("button", { name: "Full screen" }).click();
  flush();
};
const workspace = () => screen.getByRole("main", { hidden: true });
const inFullscreen = () => workspace().classList.contains("remote-desktop-workspace-fullscreen");

describe("remote desktop full screen", () => {
  afterEach(() => vi.useRealTimers());

  it("keeps the same viewer page through enter and leave", () => {
    mount();
    const viewer = screen.getByTitle("Sunshine remote desktop");
    const source = viewer.getAttribute("src");
    enter();
    expect(inFullscreen()).toBe(true);
    screen.getByRole("button", { name: "Exit full screen", hidden: true }).click();
    flush();
    expect(inFullscreen()).toBe(false);
    expect(screen.getByTitle("Sunshine remote desktop")).toBe(viewer);
    expect(viewer.getAttribute("src")).toBe(source);
  });

  it.each(["Disconnect", "Back to CodeBot"])("leaves on %s", async (name) => {
    const view = mount();
    enter();
    screen.getByRole("button", { name, hidden: true }).click();
    await Promise.resolve();
    flush();
    expect(view.open.at(-1)).toBe(false);
    expect(inFullscreen()).toBe(false);
  });

  it("leaves when the session fails", () => {
    const view = mount();
    enter();
    view.setFailure("The connection failed.");
    flush();
    expect(view.open.at(-1)).toBe(false);
    expect(inFullscreen()).toBe(false);
  });

  it("leaves when the session reports an error and when the view goes away", () => {
    const view = mount();
    enter();
    view.setCurrent({ ...session, phase: "error", errorCode: "host_permissions_required" });
    flush();
    expect(view.open.at(-1)).toBe(false);
    view.setCurrent(session);
    view.setMounted(false);
    flush();
    expect(view.open.at(-1)).toBe(false);
  });

  it("shows the bar only after the pointer rests at the top edge", () => {
    vi.useFakeTimers();
    const view = mount();
    enter();
    const header = () => workspace().querySelector("header");
    const revealed = () => header()?.classList.contains("remote-desktop-header-revealed");
    view.native()?.onPointer(0);
    vi.advanceTimersByTime(100);
    view.native()?.onPointer(120);
    vi.advanceTimersByTime(1000);
    flush();
    expect(revealed()).toBe(false);
    view.native()?.onPointer(1);
    vi.advanceTimersByTime(400);
    flush();
    expect(revealed()).toBe(true);
    view.native()?.onPointer(null);
    vi.advanceTimersByTime(700);
    flush();
    expect(revealed()).toBe(false);
  });

  it("puts the controls into the Mac title bar and answers its buttons", () => {
    let items: string[] = [];
    const view = mount((next) => {
      items = next.map((item) => item.id);
    });
    enter();
    expect(items).toEqual(["exit", "back", "disconnect"]);
    view.native()?.onAction?.("exit", 62);
    flush();
    expect(inFullscreen()).toBe(false);
  });

  it("switches with the menu shortcut", () => {
    const view = mount();
    view.native()?.onToggle();
    flush();
    expect(inFullscreen()).toBe(true);
    view.native()?.onToggle();
    flush();
    expect(inFullscreen()).toBe(false);
  });
});
