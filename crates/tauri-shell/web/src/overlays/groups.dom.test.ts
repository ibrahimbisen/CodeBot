// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: test doubles and parsed fixtures: the stubs hold only the members the test reads.
import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";
import { describe, expect, it } from "vitest";
import { type OverlayGroups, useOverlayGroups } from "./groups";
import { isOverlaySurface } from "./surface";

describe("overlay groups of the Tauri shell", () => {
  it("puts the real island, dock, browser dock and Picture in Picture calls into the mock and keeps the other browser calls", () => {
    const mockBrowser = { openPictureInPicture: () => "mock", listTabs: () => "mock tabs" };
    const api = {
      dynamicIsland: "mock",
      agentDock: "mock",
      browserDock: "mock",
      browser: mockBrowser,
      getAppInfo: async () => ({ platform: "darwin" }),
    } as unknown as CodeBotDesktopApi;
    const real = () => "real";
    const groups = {
      available: true,
      dynamicIsland: { getPreference: real },
      agentDock: { getPresentation: real },
      browserDock: { publishPresentation: real },
      browser: {
        openPictureInPicture: real,
        closePictureInPicture: real,
        dockPictureInPicture: real,
        hidePictureInPicture: real,
        onPictureInPictureEvent: real,
      },
    } as unknown as OverlayGroups;
    useOverlayGroups(api, groups);
    expect(api.dynamicIsland).toBe(groups.dynamicIsland);
    expect(api.agentDock).toBe(groups.agentDock);
    expect(api.browserDock).toBe(groups.browserDock);
    expect(api.browser.openPictureInPicture).toBe(real);
    expect(api.browser.onPictureInPictureEvent).toBe(real);
    expect((api.browser as unknown as typeof mockBrowser).listTabs()).toBe("mock tabs");
  });

  it("keeps the app info where the island can show and marks it unavailable elsewhere", async () => {
    const make = () =>
      ({ browser: {}, getAppInfo: async () => ({ platform: "linux" }) }) as unknown as CodeBotDesktopApi;
    const groups = (available: boolean) => ({ available, browser: {} }) as unknown as OverlayGroups;
    const shown = make();
    useOverlayGroups(shown, groups(true));
    expect(await shown.getAppInfo()).toEqual({ platform: "linux" });
    const wayland = make();
    useOverlayGroups(wayland, groups(false));
    expect(await wayland.getAppInfo()).toEqual({ platform: "linux", dynamicIslandUnavailable: true });
  });

  it("knows the overlay surfaces", () => {
    expect(isOverlaySurface("dynamic-island")).toBe(true);
    expect(isOverlaySurface("agent-dock")).toBe(true);
    expect(isOverlaySurface("browser-pip")).toBe(true);
    expect(isOverlaySurface("computer-use-highlight")).toBe(true);
    expect(isOverlaySurface("computer-use-permission-help")).toBe(true);
    expect(isOverlaySurface("browser-dock")).toBe(false);
    expect(isOverlaySurface(null)).toBe(false);
  });
});
