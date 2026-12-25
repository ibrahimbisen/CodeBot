import { setFileSaver } from "@codebot/ui/save-file";
import { isDynamicRecord } from "../../../../packages/contracts/src/runtime-values";

const PLAIN_TYPE = "application/octet-stream";

export function savedName(answer: unknown): string | null {
  if (!isDynamicRecord(answer)) throw new Error("The answer of the save is invalid.");
  if (answer.name === null || typeof answer.name === "string") return answer.name;
  throw new Error("The answer of the save is invalid.");
}

export function installFileSaver(target: Window = window): void {
  const tauri = target.__TAURI__;
  if (!tauri) return;
  setFileSaver(async (blob, name) => {
    const bytes = new Uint8Array(await blob.arrayBuffer());
    const type = blob.type.split(";")[0]?.trim().toLowerCase();
    return savedName(
      await tauri.core.invoke("page_save_file", bytes, {
        headers: { "x-velm-name": encodeURIComponent(name), "x-velm-mime": type || PLAIN_TYPE },
      }),
    );
  });
}
