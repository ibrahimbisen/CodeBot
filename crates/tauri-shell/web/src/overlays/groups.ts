// The overlay windows of the Tauri shell (Dynamic Island, agent dock, browser Picture in Picture) and the browser
// dock group (its presentation; the shell's browser is a pane, so the inline dock shows). When the shell has
// them on (the default; CODEBOT_TAURI_OVERLAYS=0 turns them off, see crates/tauri-shell/src/overlays), the preview
// mock keeps the rest of window.codebot but takes the real preload groups for these features, so the renderer
// publishes to Rust and Rust opens the windows.
import type { CodeBotDesktopApi } from "@codebot/contracts/ipc";

type Browser = CodeBotDesktopApi["browser"];

export interface OverlayGroups {
  /** Whether the shell can show the island and dock here (no on Linux Wayland: `dynamicIslandUnavailable`). */
  available: boolean;
  dynamicIsland: CodeBotDesktopApi["dynamicIsland"];
  agentDock: CodeBotDesktopApi["agentDock"];
  browserDock: CodeBotDesktopApi["browserDock"];
  agent: Pick<
    CodeBotDesktopApi["agent"],
    | "respondToBrowserSecret"
    | "importAttachmentData"
    | "discardDraftAttachment"
    | "readConversationPage"
    | "readTask"
    | "readChannel"
  >;
  servers: Pick<CodeBotDesktopApi["servers"], "list">;
  browser: Pick<
    Browser,
    | "openPictureInPicture"
    | "closePictureInPicture"
    | "dockPictureInPicture"
    | "hidePictureInPicture"
    | "onPictureInPictureEvent"
  >;
}

let loading: Promise<OverlayGroups | null> | undefined;

/** The real preload groups, once; `null` while the shell has the overlay windows off. */
export function overlayGroups(): Promise<OverlayGroups | null> {
  loading ??= load();
  return loading;
}

async function load(): Promise<OverlayGroups | null> {
  const tauri = window.__TAURI__;
  if (!tauri) return null;
  const state = await tauri.core.invoke("ipc_invoke", { channel: "shell:overlays-state", args: [] }).catch(() => null);
  if (!state) return null;
  await import("../../../../../src/preload/index");
  const real = window.codebot;
  return {
    available: typeof state === "object" && "available" in state && state.available === true,
    dynamicIsland: real.dynamicIsland,
    agentDock: real.agentDock,
    browserDock: real.browserDock,
    agent: {
      respondToBrowserSecret: real.agent.respondToBrowserSecret,
      importAttachmentData: real.agent.importAttachmentData,
      discardDraftAttachment: real.agent.discardDraftAttachment,
      readConversationPage: real.agent.readConversationPage,
      readTask: real.agent.readTask,
      readChannel: real.agent.readChannel,
    },
    servers: { list: real.servers.list },
    browser: {
      openPictureInPicture: real.browser.openPictureInPicture,
      closePictureInPicture: real.browser.closePictureInPicture,
      dockPictureInPicture: real.browser.dockPictureInPicture,
      hidePictureInPicture: real.browser.hidePictureInPicture,
      onPictureInPictureEvent: real.browser.onPictureInPictureEvent,
    },
  };
}

/** Puts the real groups into a mock window.codebot, and tells the app when the island cannot show here. */
export function useOverlayGroups(api: CodeBotDesktopApi, groups: OverlayGroups): void {
  if (!groups.available) {
    const getAppInfo = api.getAppInfo.bind(api);
    api.getAppInfo = async () => ({ ...(await getAppInfo()), dynamicIslandUnavailable: true });
  }
  api.dynamicIsland = groups.dynamicIsland;
  api.agentDock = groups.agentDock;
  api.browserDock = groups.browserDock;
  Object.assign(api.browser, groups.browser);
}
