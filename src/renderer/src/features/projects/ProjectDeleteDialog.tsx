import { ConfirmDialog } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createSignal, Show } from "solid-js";
import { useProjects } from "./projects-context";

/** Asks before a project is deleted, and says what happens to its agents, chats, files and inner projects. */
export function ProjectDeleteDialog(props: { projectId: string; onClose: () => void }) {
  const { t, errorMessage } = useText();
  const projects = useProjects();
  const [error, setError] = createSignal<string | null>(null);
  const project = () => projects.project(props.projectId);
  return (
    <ConfirmDialog
      open
      onCancel={props.onClose}
      title={t("project.settings.deleteTitle")}
      description={t("project.settings.deleteDescription", { name: project()?.name ?? "" })}
      confirmLabel={t("project.settings.deleteConfirm")}
      error={error() ?? undefined}
      onConfirm={async () => {
        setError(null);
        try {
          await projects.deleteProject(props.projectId);
          props.onClose();
        } catch (cause) {
          setError(errorMessage(cause, t("project.settings.failed")));
        }
      }}
    >
      <ul class="project-delete-effects">
        <li>{t("project.delete.agents")}</li>
        <li>{t("project.delete.keptAgents")}</li>
        <li>
          {t("project.delete.files")}
          <Show when={project()?.mainFolder}>
            {(folder) => (
              <>
                {" "}
                <code>{folder()}</code>
              </>
            )}
          </Show>
        </li>
        <li>{t("project.delete.inner")}</li>
      </ul>
    </ConfirmDialog>
  );
}
