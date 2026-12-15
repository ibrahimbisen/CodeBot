import { type BlockedFolder, LOCAL_SERVER_ID } from "@codebot/contracts/ipc";
import { toast } from "@codebot/ui";
import { currentText } from "@codebot/ui/text";
import { appPort } from "../../app-port";

const TOAST_ID = "folder-access-blocked";
let checked = false;

/** The folders to check at the start: the working folder of each local agent, the most used first. */
function startupFolders(agents: readonly { workspacePath?: string | null; hiddenAt?: string }[]): string[] {
  const folders = new Set<string>();
  for (const agent of agents) {
    const path = agent.workspacePath?.trim();
    if (path && !agent.hiddenAt) folders.add(path);
  }
  return [...folders].slice(0, 50);
}

/** The text of the banner for the first refused folder. */
function blockedFolderText(blocked: readonly BlockedFolder[]): { title: string; description: string } | null {
  const first = blocked[0];
  if (!first) return null;
  const { t } = currentText();
  const body = t(first.cloud ? "composer.folderAccess.startupBodyCloud" : "composer.folderAccess.startupBody", {
    path: first.displayPath,
  });
  const more = blocked.length > 1 ? ` ${t("composer.folderAccess.startupMore", { count: blocked.length - 1 })}` : "";
  return { title: t("composer.folderAccess.startupTitle"), description: `${body}${more}` };
}

/**
 * Once per app start (main window): when macOS refuses the app's data folder or the working folder of an agent, a
 * banner tells it before the first chat fails, with a button that opens the privacy page.
 */
export async function checkFolderAccessAtStart(): Promise<void> {
  if (checked) return;
  checked = true;
  if (!navigator.userAgent.includes("Mac")) return;
  const port = appPort();
  const agents = await port.agent.listAgents(LOCAL_SERVER_ID).catch(() => []);
  const result = await port.checkFolderAccess({ folders: startupFolders(agents) }).catch(() => null);
  const text = result && blockedFolderText(result.blocked);
  const first = result?.blocked[0];
  if (!text || !first) return;
  const { t } = currentText();
  toast.warning(text.title, {
    id: TOAST_ID,
    description: text.description,
    duration: Number.POSITIVE_INFINITY,
    action: {
      label: t("composer.folderAccess.openSettings"),
      onClick: () => void port.openExternal(first.pane).catch(() => undefined),
    },
    report: { operation: "agent", source: "system", cause_code: "permission" },
  });
}
