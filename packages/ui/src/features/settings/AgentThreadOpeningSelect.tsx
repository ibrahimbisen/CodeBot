import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@codebot/ui";
import type { JSX } from "@solidjs/web";
import { useText } from "../../text";

const THREAD_OPENING_LABEL = {
  "when-asked": "reply.threads.whenAsked",
  "when-helpful": "reply.threads.whenHelpful",
} as const;

type ThreadOpening = keyof typeof THREAD_OPENING_LABEL;

const options: ThreadOpening[] = ["when-asked", "when-helpful"];

export function AgentThreadOpeningSelect(props: {
  value: ThreadOpening;
  onChange: (value: ThreadOpening) => void;
  disabled?: boolean | undefined;
  mount?: HTMLElement | undefined;
}): JSX.Element {
  const { t } = useText();
  return (
    <Select<ThreadOpening>
      class="settings-modal-select"
      options={options}
      value={props.value}
      onChange={(opening) => opening && opening !== props.value && props.onChange(opening)}
      disabled={props.disabled}
      placement="bottom-end"
      itemComponent={(itemProps) => (
        <SelectItem item={itemProps.item}>{t(THREAD_OPENING_LABEL[itemProps.item.rawValue])}</SelectItem>
      )}
    >
      <SelectTrigger size="sm" aria-label={t("reply.threads.title")}>
        <SelectValue<ThreadOpening>>{(state) => t(THREAD_OPENING_LABEL[state.selectedOption()])}</SelectValue>
      </SelectTrigger>
      <SelectContent mount={props.mount} />
    </Select>
  );
}
