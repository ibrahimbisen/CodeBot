import {
  attachmentFileExtension,
  isHtmlFileName,
  isSupportedAttachmentName,
} from "@codebot/contracts/attachment-files";

export type FileLinkTarget = { kind: "shared"; path: string } | { kind: "workspace"; agentId: string; path: string };

export interface FileOpenRoute {
  name: string;
  serverId: string;
  hostedRuntime: boolean;
  openInBrowser: () => Promise<void>;
  openInApp: () => void;
}

// A chat link or a file card for a local HTML file opens the file in the default browser of this
// computer. A file on a joined server, a file in the web client and every other file type keep the
// in-app behavior. If the browser open fails, the in-app view opens.
export function routeFileOpen(route: FileOpenRoute): "browser" | "app" {
  if (route.serverId !== "local" || route.hostedRuntime || !isHtmlFileName(route.name)) {
    route.openInApp();
    return "app";
  }
  void route.openInBrowser().catch(() => route.openInApp());
  return "browser";
}

export interface FileLinkOpenRoute extends FileOpenRoute {
  /** Opens the file or folder with the default app of this computer (`shell.openPath`, Finder for a folder). */
  openWithSystem: () => Promise<void>;
  onSystemOpenFailed: (error: unknown) => void;
}

// A chat link to a local file. An HTML file opens in the browser, a file the app can show (text, code, pictures,
// PDF, documents) opens in the app, and every other file and every folder opens with the default app of this computer:
// an installer (.dmg, .pkg) in Installer or Finder, a folder in Finder. When that fails (for example, the file was
// deleted), the caller shows the error.
export function routeFileLinkOpen(route: FileLinkOpenRoute): "browser" | "app" | "system" {
  if (route.serverId !== "local" || route.hostedRuntime || isHtmlFileName(route.name) || opensInApp(route.name)) {
    return routeFileOpen(route);
  }
  void route.openWithSystem().catch((error: unknown) => route.onSystemOpenFailed(error));
  return "system";
}

function opensInApp(path: string): boolean {
  return !/[/\\]$/u.test(path.trim()) && isSupportedAttachmentName(path) && attachmentFileExtension(path) !== "zip";
}
