import { toast } from "@codebot/ui";
import { connectClipboardHost } from "@codebot/ui/clipboard";
import { currentText } from "@codebot/ui/text";

export { copyText, writeClipboardText } from "@codebot/ui/clipboard";

declare global {
  interface Window {
    __codebotWriteClipboard?: (text: string) => Promise<unknown>;
  }
}

const COPY_FAILED_TOAST = "clipboard-copy-failed";
const NATIVE_COPY_FAILED = "codebot-copy-failed";

function copyFailed(): void {
  toast.error(currentText().t("app.clipboard.copyFailed"), { id: COPY_FAILED_TOAST });
}

connectClipboardHost({
  writeNative: async (text) => (await window.__codebotWriteClipboard?.(text)) === true,
  copyFailed,
});

window.addEventListener(NATIVE_COPY_FAILED, copyFailed);
