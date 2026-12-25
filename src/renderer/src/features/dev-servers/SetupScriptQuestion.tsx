import { ConfirmDialog, SquareTerminal } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { Show } from "solid-js";
import { answerSetupQuestion, setupQuestion } from "./dev-servers-store";
import "./dev-servers.css";

/** Asks before a setup command of the project folder starts by itself for the first time. */
export function SetupScriptQuestion() {
  const { t } = useText();
  return (
    <Show when={setupQuestion()}>
      {(question) => (
        <ConfirmDialog
          open
          tone="default"
          icon={<SquareTerminal />}
          initialFocus="cancel"
          title={t("panel.projectScripts.setupQuestion.title")}
          description={t("panel.projectScripts.setupQuestion.description", { file: ".codebot/actions.json" })}
          confirmLabel={t("panel.projectScripts.setupQuestion.run")}
          cancelLabel={t("panel.projectScripts.setupQuestion.skip")}
          onCancel={() => void answerSetupQuestion(false)}
          onConfirm={() => void answerSetupQuestion(true)}
        >
          <pre class="project-setup-command">{question().script.command}</pre>
        </ConfirmDialog>
      )}
    </Show>
  );
}
