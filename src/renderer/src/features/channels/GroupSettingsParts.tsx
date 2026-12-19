import { Button, Input, Pencil } from "@codebot/ui";
import type { JSX } from "@solidjs/web";
import { createSignal, Show } from "solid-js";

/** A text that shows as plain words. A click, or Enter, turns it into an input. Enter or leaving saves; Escape undoes. */
export function ClickToEdit(props: {
  value: string;
  placeholder: string;
  /** Names the field for a screen reader, with the value inside. */
  buttonLabel: string;
  inputLabel: string;
  maxlength: number;
  class?: string;
  onInput: (value: string) => void;
  onCommit: () => void;
}) {
  const [editing, setEditing] = createSignal(false);
  let start = "";
  let input: HTMLInputElement | undefined;
  let cancelled = false;

  function open(): void {
    start = props.value;
    cancelled = false;
    setEditing(true);
    requestAnimationFrame(() => {
      input?.focus({ preventScroll: true });
      input?.select();
    });
  }

  function close(): void {
    if (!editing()) return;
    setEditing(false);
    if (cancelled) {
      props.onInput(start);
      return;
    }
    if (props.value !== start) props.onCommit();
  }

  return (
    <div class={props.class ? `gs-edit ${props.class}` : "gs-edit"}>
      <Show
        when={editing()}
        fallback={
          <Button type="button" variant="ghost" class="gs-edit-button" aria-label={props.buttonLabel} onClick={open}>
            <span class={["gs-edit-text", { "gs-edit-empty": props.value.trim() === "" }]} dir="auto">
              {props.value.trim() === "" ? props.placeholder : props.value}
            </span>
            <Pencil class="gs-edit-icon" aria-hidden="true" />
          </Button>
        }
      >
        <Input
          ref={(element: HTMLInputElement) => (input = element)}
          class="gs-edit-input"
          aria-label={props.inputLabel}
          placeholder={props.placeholder}
          maxlength={props.maxlength}
          value={props.value}
          onValueChange={props.onInput}
          onKeyDown={(event: KeyboardEvent) => {
            if (event.key === "Enter") {
              event.preventDefault();
              input?.blur();
            } else if (event.key === "Escape") {
              event.preventDefault();
              event.stopPropagation();
              cancelled = true;
              input?.blur();
            }
          }}
          onBlur={close}
        />
      </Show>
    </div>
  );
}

export function QuickAction(props: { icon: JSX.Element; label: string; onClick?: () => void }) {
  return (
    <Button type="button" variant="ghost" class="gs-quick-action" onClick={() => props.onClick?.()}>
      {props.icon}
      <span>{props.label}</span>
    </Button>
  );
}

export function GroupHeading(props: { id: string; title: string; count?: number | undefined; level?: 3 | 4 }) {
  return (
    <div class="gs-heading">
      {props.level === 4 ? (
        <h4 id={props.id} class="gs-subtitle">
          {props.title}
        </h4>
      ) : (
        <h3 id={props.id} class="gs-title">
          {props.title}
        </h3>
      )}
      <Show when={props.count !== undefined}>
        <span class="gs-count">{props.count}</span>
      </Show>
    </div>
  );
}
