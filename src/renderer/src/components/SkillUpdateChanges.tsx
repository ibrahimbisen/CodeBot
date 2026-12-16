import { useText } from "@codebot/ui/text";
import { For, Show } from "solid-js";
import type { SkillUpdateChanges } from "../skill-update-changes";

/** The file lists of a community skill update, and a warning line when scripts change. */
export function SkillUpdateChangesList(props: { changes: SkillUpdateChanges }) {
  const { t } = useText();
  const lines = () =>
    [
      ["skill.confirm.updateAdded", props.changes.added],
      ["skill.confirm.updateChanged", props.changes.changed],
      ["skill.confirm.updateRemoved", props.changes.removed],
    ] as const;
  return (
    <div class="skill-update-changes">
      <For each={lines()}>
        {([key, files]) => (
          <Show when={files.length > 0}>
            <p>{t(key, { files: files.join(", ") })}</p>
          </Show>
        )}
      </For>
      <Show when={props.changes.scripts.length > 0}>
        <p role="alert">
          <strong>{t("skill.confirm.updateScripts", { files: props.changes.scripts.join(", ") })}</strong>
        </p>
      </Show>
    </div>
  );
}
