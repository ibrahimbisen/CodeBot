import { createSignal } from "solid-js";

const ALL_ACCOUNTS_USAGE_STORAGE_KEY = "codebot:all-accounts-usage";

let unsavedPreference: boolean | undefined;

function readAllAccountsUsage(): boolean {
  if (unsavedPreference !== undefined) return unsavedPreference;
  try {
    return window.localStorage.getItem(ALL_ACCOUNTS_USAGE_STORAGE_KEY) === "on";
  } catch {
    return false;
  }
}

function writeAllAccountsUsage(shown: boolean): void {
  try {
    if (shown) window.localStorage.setItem(ALL_ACCOUNTS_USAGE_STORAGE_KEY, "on");
    else window.localStorage.removeItem(ALL_ACCOUNTS_USAGE_STORAGE_KEY);
    unsavedPreference = undefined;
  } catch {
    unsavedPreference = shown;
  }
}

const [allAccountsUsage, setAllAccountsUsageSignal] = createSignal(readAllAccountsUsage());

function readStorageIntoSignal(event: StorageEvent): void {
  if (event.key !== null && event.key !== ALL_ACCOUNTS_USAGE_STORAGE_KEY) return;
  setAllAccountsUsageSignal(readAllAccountsUsage());
}

if (typeof window !== "undefined") {
  window.addEventListener("storage", readStorageIntoSignal);
  import.meta.hot?.dispose(() => {
    window.removeEventListener("storage", readStorageIntoSignal);
  });
}

export function useAllAccountsUsage(): () => boolean {
  return allAccountsUsage;
}

export function setAllAccountsUsage(shown: boolean): void {
  writeAllAccountsUsage(shown);
  setAllAccountsUsageSignal(shown);
}
