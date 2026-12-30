import { createSignal } from "solid-js";

const COMPUTER_USAGE_STORAGE_KEY = "codebot:computer-usage";

let unsavedPreference: boolean | undefined;

function readComputerUsage(): boolean {
  if (unsavedPreference !== undefined) return unsavedPreference;
  try {
    return window.localStorage.getItem(COMPUTER_USAGE_STORAGE_KEY) !== "off";
  } catch {
    return true;
  }
}

function writeComputerUsage(shown: boolean): void {
  try {
    if (shown) window.localStorage.removeItem(COMPUTER_USAGE_STORAGE_KEY);
    else window.localStorage.setItem(COMPUTER_USAGE_STORAGE_KEY, "off");
    unsavedPreference = undefined;
  } catch {
    unsavedPreference = shown;
  }
}

const [computerUsage, setComputerUsageSignal] = createSignal(readComputerUsage());

function readStorageIntoSignal(event: StorageEvent): void {
  if (event.key !== null && event.key !== COMPUTER_USAGE_STORAGE_KEY) return;
  setComputerUsageSignal(readComputerUsage());
}

if (typeof window !== "undefined") {
  window.addEventListener("storage", readStorageIntoSignal);
  import.meta.hot?.dispose(() => {
    window.removeEventListener("storage", readStorageIntoSignal);
  });
}

export function useComputerUsage(): () => boolean {
  return computerUsage;
}

export function setComputerUsage(shown: boolean): void {
  writeComputerUsage(shown);
  setComputerUsageSignal(shown);
}
