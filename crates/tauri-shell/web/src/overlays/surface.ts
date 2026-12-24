// The page of an overlay window of the Tauri shell (`index.html?surface=...`): the Dynamic Island and the agent dock
// mount through the Electron helper entry (src/renderer/src/helper.tsx, as helper.html does), browser Picture in
// Picture mounts its page and its hover controls (Electron's browser-pip.html and browser-pip-controls.html, two web
// views there) in one document, with the controls as the top 30 points.
import { overlayGroups, useOverlayGroups } from "./groups";
import { installPointerForward } from "./pointer-forward";
import { installReclaim } from "./reclaim";

const PIP_CONTROLS_HEIGHT = 30;

export const OVERLAY_SURFACES = [
  "dynamic-island",
  "agent-dock",
  "browser-pip",
  "computer-use-highlight",
  "computer-use-permission-help",
] as const;

export function isOverlaySurface(surface: string | null): surface is (typeof OVERLAY_SURFACES)[number] {
  return OVERLAY_SURFACES.some((name) => name === surface);
}

export async function startOverlaySurface(surface: string, root: HTMLElement, app: boolean): Promise<void> {
  if (app) await import("../../../../../src/preload/index");
  else await startMock(surface);
  installPointerForward();
  const tauri = window.__TAURI__;
  installReclaim(tauri ? (cmd, args) => tauri.core.invoke(cmd, args) : undefined);
  if (surface === "browser-pip") {
    await mountPictureInPicture(root);
    return;
  }
  if (surface === "dynamic-island") installIslandContextMenu();
  await import("../../../../../src/renderer/src/helper");
}

async function startMock(surface: string): Promise<void> {
  const groups = await overlayGroups();
  const { createMockCodeBot } = await import("../../../../../src/renderer/src/preview/mock-codebot");
  const api = createMockCodeBot().api;
  if (groups) useOverlayGroups(api, groups);
  if (groups && surface === "agent-dock") {
    Object.assign(api.agent, groups.agent);
    Object.assign(api.servers, groups.servers);
  }
  window.codebot = api;
}

/** `context-menu` of the island window (not on editable fields): the native menu with "Hide Dynamic Island". */
function installIslandContextMenu(): void {
  window.addEventListener("contextmenu", (event) => {
    const target = event.target;
    if (target instanceof Element && target.closest("input, textarea, [contenteditable='true']")) return;
    event.preventDefault();
    void window.__TAURI__?.core
      .invoke("ipc_invoke", { channel: "shell:overlays-context-menu", args: [] })
      .catch(() => undefined);
  });
}

async function mountPictureInPicture(root: HTMLElement): Promise<void> {
  await import("../../../../../src/renderer/src/features/browser/browser-pip");
  root.id = "browser-pip-page";
  const controls = document.createElement("div");
  controls.id = "root";
  controls.style.cssText = `position:fixed;inset:0 0 auto 0;height:${PIP_CONTROLS_HEIGHT}px;z-index:2147483647;background:transparent`;
  document.body.append(controls);
  await import("../../../../../src/renderer/src/features/browser/browser-pip-controls");
  controls.id = "browser-pip-controls";
  root.id = "root";
}
