import type { JSX } from "@solidjs/web";
import { createEffect, omit, onSettled } from "solid-js";
import { Textarea, type TextareaProps } from "../form";

export interface GrowingTextareaProps extends Omit<TextareaProps, "ref" | "rows"> {
  value: string;
  ref?: (element: HTMLTextAreaElement) => void;
}

export function GrowingTextarea(props: GrowingTextareaProps): JSX.Element {
  const textareaProps = omit(props, "ref");
  let textarea: HTMLTextAreaElement | undefined;

  function fitHeight(): void {
    if (!textarea?.isConnected) return;
    textarea.style.height = "auto";
    if (textarea.scrollHeight === 0) {
      textarea.style.removeProperty("height");
      return;
    }
    const border = textarea.offsetHeight - textarea.clientHeight;
    textarea.style.height = `${textarea.scrollHeight + border}px`;
  }

  createEffect(
    () => props.value,
    () => fitHeight(),
  );
  onSettled(() => fitHeight());

  return (
    <Textarea
      {...textareaProps}
      rows={1}
      ref={(element) => {
        textarea = element;
        props.ref?.(element);
      }}
    />
  );
}

export function isPlainEnter(event: KeyboardEvent): boolean {
  return (
    event.key === "Enter" &&
    !event.shiftKey &&
    !event.altKey &&
    !event.metaKey &&
    !event.ctrlKey &&
    !event.isComposing &&
    event.keyCode !== 229
  );
}

const RECOMMENDED_MARK = /\s*\(recommended\)\s*/iu;

export function questionOptionLabel(label: string): { text: string; recommended: boolean } {
  if (!RECOMMENDED_MARK.test(label)) return { text: label, recommended: false };
  const text = label.replace(RECOMMENDED_MARK, " ").trim();
  return { text: text || label, recommended: true };
}
