import { currentText } from "./text";

interface ClipboardHost {
  writeNative: (text: string) => Promise<boolean>;
  copyFailed: () => void;
}

let host: ClipboardHost | undefined;

export function connectClipboardHost(next: ClipboardHost): void {
  host = next;
}

function writeWithCommand(text: string): boolean {
  const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const parent = previous?.closest<HTMLElement>("[role='dialog']") ?? document.body;
  const input = document.createElement("textarea");
  input.value = text;
  input.style.position = "fixed";
  input.style.opacity = "0";
  parent.appendChild(input);
  try {
    input.select();
    return document.execCommand("copy");
  } finally {
    input.remove();
    previous?.focus({ preventScroll: true });
  }
}

export async function writeClipboardQuietly(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {}
  return (await host?.writeNative(text).catch(() => false)) === true;
}

export async function writeClipboardText(text: string): Promise<void> {
  if ((await writeClipboardQuietly(text)) || writeWithCommand(text)) return;
  throw new Error(currentText().t("app.clipboard.copyFailed"));
}

export function showCopyFailed(): void {
  host?.copyFailed();
}

export async function copyText(text: string): Promise<boolean> {
  try {
    await writeClipboardText(text);
    return true;
  } catch {
    showCopyFailed();
    return false;
  }
}
