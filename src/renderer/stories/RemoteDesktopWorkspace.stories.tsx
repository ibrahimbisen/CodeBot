import type { RemoteDesktopSession } from "@codebot/contracts/ipc";
import { RemoteDesktopWorkspace } from "@codebot/ui/features/remote-desktop/RemoteDesktopWorkspace";
import { RemoteWindowEnded } from "@codebot/ui/features/remote-desktop/RemoteWindowEnded";
import type {
  RemoteFullscreenListeners,
  RemoteFullscreenPort,
} from "@codebot/ui/features/remote-desktop/remote-fullscreen";
import { DEFAULT_REMOTE_STREAM_SETTINGS } from "@codebot/ui/features/remote-desktop/remote-stream-settings";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import macDesktopMock from "./assets/remote-desktop-mac-mock.png";
import { STORY_SERVERS } from "./fixtures";

const remoteServer = STORY_SERVERS.find((server) => server.kind === "remote");
if (!remoteServer) throw new Error("The remote desktop story requires a remote server fixture.");

const server = { ...remoteServer, state: "online" as const, remoteDesktopAvailable: true };
const sessionId = "storybook-remote-desktop";
const session: RemoteDesktopSession = {
  id: sessionId,
  serverId: server.id,
  viewerUrl: createMockViewerUrl(macDesktopMock, sessionId),
  viewerGrant: "storybook-grant",
  displays: [
    { id: "1", label: "Built-in Retina Display", width: 3024, height: 1964, primary: true },
    { id: "2", label: "LG HDR WFHD", width: 2560, height: 1080, primary: false },
    { id: "3", label: "Studio Display", width: 5120, height: 2880, primary: false },
    { id: "4", label: "iPad Pro — Sidecar", width: 2732, height: 2048, primary: false },
  ],
  selectedDisplayId: "1",
  phase: "connected",
  transport: "p2p",
  errorCode: null,
  message: "Remote control connected.",
  createdAt: "2026-08-21T12:00:00.000Z",
  grantExpiresAt: "2026-08-21T12:01:00.000Z",
};

const args: Parameters<typeof RemoteDesktopWorkspace>[0] = {
  visible: true,
  platform: "darwin",
  server,
  session,
  connecting: false,
  connectionError: null,
  connectionErrorCode: null,
  onHide: fn(),
  onRetry: fn(async () => undefined),
  onSelectDisplay: fn(async () => undefined),
  onDisconnect: fn(async () => undefined),
};

const meta = {
  title: "Team/RemoteDesktopWorkspace",
  component: RemoteDesktopWorkspace,
  args,
  decorators: [(Story) => <div style="height: 720px; background: var(--codebot-bg-canvas);">{Story()}</div>],
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof RemoteDesktopWorkspace>;

export default meta;
type Story = StoryObj<typeof meta>;

export const ConnectedP2P: Story = {};

export const ConnectedSingleDisplay: Story = {
  args: {
    session: { ...session, displays: session.displays.slice(0, 1) },
  },
};

export const Connecting: Story = {
  args: {
    session: { ...session, phase: "connecting", transport: "unknown", message: "Connecting through Sunshine…" },
    connecting: true,
  },
};

export const ConnectionError: Story = {
  args: {
    session: undefined,
    connectionError: "The direct P2P connection could not start.",
  },
};

export const ScreenRecordingBlocked: Story = {
  args: {
    session: undefined,
    connectionError: "The host has not allowed CodeBot to record its screen.",
    connectionErrorCode: "host_permissions_required",
  },
};

export const UpdateRequired: Story = {
  args: { server: { ...server, remoteDesktopAvailable: false }, session: undefined },
};

/** The host screen is locked. The mock viewer also draws the text of an older host with another name: it must not show. */
export const ScreenLocked: Story = {
  args: { session: { ...session, viewerUrl: createMockViewerUrl(macDesktopMock, sessionId, true) } },
};

const streamArgs = { streamSettings: DEFAULT_REMOTE_STREAM_SETTINGS, onStreamSettingsChange: fn() };

export const FullScreen: Story = {
  args: { ...streamArgs, fullscreen: createStoryFullscreen() },
};

export const FullScreenWidePicture: Story = {
  args: {
    ...streamArgs,
    fullscreen: createStoryFullscreen(),
    session: { ...session, viewerUrl: createMockViewerUrl(createPicture(3440, 1440), sessionId) },
  },
};

export const FullScreenNarrowPicture: Story = {
  args: {
    ...streamArgs,
    fullscreen: createStoryFullscreen(),
    session: { ...session, viewerUrl: createMockViewerUrl(createPicture(1200, 1600), sessionId) },
  },
};

export const FullScreenMacTitleBar: Story = {
  args: { ...streamArgs, platform: "darwin", fullscreen: createStoryFullscreen(true) },
};

export const OpenInNewWindow: Story = {
  args: { ...streamArgs, onOpenInNewWindow: fn(), fullscreen: createStoryFullscreen() },
};

const ownWindow = { onMoveBack: fn(), onClose: fn() };

export const OwnWindow: Story = {
  args: {
    ...streamArgs,
    ownWindow,
    fullscreen: createStoryFullscreen(),
    streamSettings: DEFAULT_REMOTE_STREAM_SETTINGS,
    onStreamSettingsChange: fn(),
  },
};

export const OwnWindowFailed: Story = {
  args: { ownWindow, session: undefined, connectionError: "The direct P2P connection could not start." },
};

export const OwnWindowEnded: Story = {
  render: () => (
    <RemoteWindowEnded
      platform="darwin"
      name={server.name}
      title="Remote session ended"
      message={`Remote control of ${server.name} is closed.`}
      canRetry
      onRetry={fn()}
      onClose={fn()}
    />
  ),
};

function createStoryFullscreen(macTitleBar = false): RemoteFullscreenPort {
  let listeners: RemoteFullscreenListeners | undefined;
  let on = false;
  const apply = (next: boolean) => {
    on = next;
    listeners?.onChange(next);
  };
  return {
    shortcut: "⌃⌘F",
    setSession: (open) => {
      if (!open && on) apply(false);
    },
    setFullscreen: apply,
    ...(macTitleBar && {
      setBar: (items) => {
        Object.assign(window, { storyRemoteBar: items.map((item) => item.id) });
      },
    }),
    subscribe: (next) => {
      listeners = next;
      Object.assign(window, { storyRemoteFullscreen: next });
      return () => {
        listeners = undefined;
      };
    },
  };
}

function createPicture(width: number, height: number) {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}">
    <rect width="100%" height="100%" fill="#1d3b6e"/>
    <rect x="8" y="8" width="${width - 16}" height="${height - 16}" fill="none" stroke="#ffd34d" stroke-width="16"/>
    <circle cx="${width / 2}" cy="${height / 2}" r="${Math.min(width, height) / 3}" fill="#e2603c"/>
    <text x="50%" y="50%" fill="#fff" font-family="system-ui" font-size="80" text-anchor="middle">${width} × ${height}</text>
  </svg>`;
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

function createMockViewerUrl(imageUrl: string, id: string, locked = false) {
  const absoluteImageUrl = new URL(imageUrl, window.location.origin).href;
  const viewerState = JSON.stringify({
    source: "codebot-moonlight",
    type: "viewer-state",
    sessionId: id,
    state: "connected",
    transport: "p2p",
    message: "Remote control connected.",
  });
  const viewerAudio = JSON.stringify({
    source: "codebot-moonlight",
    type: "viewer-audio",
    sessionId: id,
    available: true,
  });
  const viewerLocked = JSON.stringify({
    source: "codebot-moonlight",
    type: "viewer-locked",
    sessionId: id,
    locked: true,
  });
  const html = `<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <style>
      * { box-sizing: border-box; }
      html, body { width: 100%; height: 100%; margin: 0; overflow: hidden; background: #050507; }
      img { display: block; width: 100%; height: 100%; object-fit: contain; }
    </style>
  </head>
  <body>
    <img src="${absoluteImageUrl}" alt="Mock Mac desktop" />
    ${locked ? '<div style="position:absolute;inset:0;display:grid;place-items:center;color:#fff;font:14px system-ui">The screen on Other-Name is locked</div>' : ""}
    <script>
      window.addEventListener("load", () => {
        setTimeout(() => {
          parent.postMessage(${viewerState}, "*");
          parent.postMessage(${viewerAudio}, "*");
          ${locked ? `parent.postMessage(${viewerLocked}, "*");` : ""}
        }, 0);
      });
    </script>
  </body>
</html>`;
  return `data:text/html;charset=utf-8,${encodeURIComponent(html)}`;
}
