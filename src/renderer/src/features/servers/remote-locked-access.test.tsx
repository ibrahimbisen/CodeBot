import type { RemoteLockedAccess } from "@codebot/contracts/ipc";
import { render, screen } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import { STORY_SERVERS } from "../../../stories/fixtures";
import { RemoteLockedAccessField } from "./RemoteLockedAccessField";

const off: RemoteLockedAccess = { state: "off", platform: "darwin", screenRecording: true, accessibility: true };

function mount(access: RemoteLockedAccess) {
  const base = STORY_SERVERS.find((item) => item.kind === "remote");
  if (!base) throw new Error("no remote server fixture");
  const setLockedAccess = vi.fn(async (input: { enabled: boolean }) => ({
    ...access,
    state: input.enabled ? ("on" as const) : ("off" as const),
  }));
  vi.stubGlobal("codebot", { remoteDesktop: { getLockedAccess: async () => access, setLockedAccess } });
  render(() => <RemoteLockedAccessField server={{ ...base, id: "srv", name: "Test Box" }} />);
  return setLockedAccess;
}

async function settle(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
  flush();
}

afterEach(() => vi.unstubAllGlobals());

describe("allow access to a joined Mac when it is locked", () => {
  it("asks before it turns it on", async () => {
    const set = mount(off);
    await settle();
    screen.getByRole("switch").click();
    flush();
    expect(set).not.toHaveBeenCalled();
    screen.getByRole("button", { name: "Allow" }).click();
    await settle();
    expect(set).toHaveBeenCalledWith({ serverId: "srv", enabled: true });
  });

  it("says which permission a person must allow at that Mac, and does not turn on", async () => {
    mount({ ...off, accessibility: false });
    await settle();
    expect(screen.getByRole("switch").hasAttribute("disabled")).toBe(true);
    expect(screen.getByText(/Accessibility is not allowed/u)).toBeTruthy();
  });

  it("shows nothing for a Windows PC", async () => {
    mount({ ...off, platform: "win32" });
    await settle();
    expect(screen.queryByRole("switch")).toBeNull();
  });
});
