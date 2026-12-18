import { ConfirmDialog } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createSignal } from "solid-js";
import { actionToast } from "../../action-toast";
import { useProjects } from "./projects-context";

export function ProjectLeaveDialog(props: { projectId: string; onClose: () => void }) {
  const { t, errorMessage } = useText();
  const projects = useProjects();
  const [error, setError] = createSignal<string | null>(null);
  const project = () => projects.project(props.projectId);
  const owner = () => project()?.sharing?.ownerName ?? t("project.sharing.ownerHost");
  return (
    <ConfirmDialog
      open
      onCancel={props.onClose}
      tone="destructive"
      title={t("project.sharing.leave.title", { project: project()?.name ?? "" })}
      description={t("project.sharing.leave.body", { owner: owner() })}
      confirmLabel={t("project.sharing.leave.confirm")}
      cancelLabel={t("project.sharing.leave.cancel")}
      error={error() ?? undefined}
      onConfirm={async () => {
        setError(null);
        try {
          await projects.leaveProject(props.projectId);
          if (projects.project(props.projectId)) actionToast.warning(t("project.sharing.leave.everyone"));
          props.onClose();
        } catch (cause) {
          setError(errorMessage(cause, t("project.settings.failed")));
        }
      }}
    />
  );
}
