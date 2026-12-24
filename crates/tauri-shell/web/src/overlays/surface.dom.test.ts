import { afterEach, describe, expect, it, vi } from "vitest";
import { isDynamicRecord } from "../../../../../packages/contracts/src/runtime-values";
import { startOverlaySurface } from "./surface";

vi.mock("electron", () => import("../electron-shim"));

const TAB = {
  id: "tab-1",
  title: "Clock",
  url: "http://localhost:3000/clock",
  loading: false,
  ownerThreadId: null,
  ownerAgentId: null,
  environment: {
    viewport: { mode: "fill", width: 1200, height: 800, deviceScaleFactor: 1, preset: null },
    colorScheme: "system",
    reducedMotion: false,
  },
  diagnosticErrorCount: 0,
  canGoBack: false,
  canGoForward: false,
  hosted: true,
};

function installTauri() {
  const calls: string[] = [];
  const invoke = (_command: string, args?: unknown) => {
    const channel = isDynamicRecord(args) && typeof args.channel === "string" ? args.channel : "";
    calls.push(channel);
    return Promise.resolve(channel === "browser:get-display-state" ? { tabs: [TAB], activeTabId: TAB.id } : null);
  };
  Object.assign(window, {
    __TAURI__: { core: { invoke }, event: { listen: () => Promise.resolve(() => undefined) } },
    __TAURI_INTERNALS__: { metadata: { currentWebview: { label: "pip-1" } } },
  });
  vi.stubGlobal("matchMedia", () => ({
    matches: false,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
  }));
  return calls;
}

describe("the page of an overlay window", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    document.body.replaceChildren();
    Reflect.deleteProperty(window, "__TAURI__");
    Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
  });

  it("asks the app for the picture of the browser in Picture in Picture, not the demo", async () => {
    const calls = installTauri();
    const root = document.createElement("div");
    root.id = "root";
    document.body.append(root);
    await startOverlaySurface("browser-pip", root, true);
    const needed = ["browser:get-display-state", "browser:set-visible", "browser:start-live-view"];
    await vi.waitFor(() => expect(calls).toEqual(expect.arrayContaining(needed)), { timeout: 5_000 });
    expect(calls).not.toContain("shell:overlays-state");
  });
});
