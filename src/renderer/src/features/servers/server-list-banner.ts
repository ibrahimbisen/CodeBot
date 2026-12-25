import type { ServerListProblem } from "@codebot/contracts/ipc";
import { toast } from "@codebot/ui";
import { currentText } from "@codebot/ui/text";
import { appPort } from "../../app-port";

const TOAST_ID = "server-list-problem";
const SEEN_KEY = "codebot.server-list-problem.seen";

function problemText(problem: ServerListProblem): { title: string; description: string } {
  const { t } = currentText();
  const file = problem.file ?? "";
  if (problem.kind === "newer")
    return { title: t("server.listProblem.unreadableTitle"), description: t("server.listProblem.newer") };
  if (problem.kind === "unreadable")
    return {
      title: t("server.listProblem.unreadableTitle"),
      description: t("server.listProblem.unreadable", { file }),
    };
  const kept = file ? ` ${t("server.listProblem.kept", { file })}` : "";
  return {
    title: t(file ? "server.listProblem.damagedTitle" : "server.listProblem.goneTitle"),
    description: `${t(problem.kind === "restored" ? "server.listProblem.restored" : "server.listProblem.lost")}${kept}`,
  };
}

/** At the start of the main window: a banner tells that the list of joined servers was damaged or cannot be read. */
export async function checkServerListAtStart(): Promise<void> {
  if (sessionStorage.getItem(SEEN_KEY)) return;
  const problem = await appPort().servers.listProblem();
  if (!problem) return;
  const { title, description } = problemText(problem);
  toast.warning(title, {
    id: TOAST_ID,
    description,
    duration: Number.POSITIVE_INFINITY,
    onDismiss: () => sessionStorage.setItem(SEEN_KEY, "yes"),
    report: { operation: "team", source: "system", cause_code: "unknown" },
  });
}
