import { createSignal } from "solid-js";
import { hostDrawsOnCpu } from "./motion-preference";

const STARTUP_ANIMATION_STORAGE_KEY = "codebot:startup-animation";

function readStartupAnimation(): boolean {
  try {
    return window.localStorage.getItem(STARTUP_ANIMATION_STORAGE_KEY) !== "off";
  } catch {
    return true;
  }
}

const [startupAnimation, setStartupAnimationShown] = createSignal(
  typeof window === "undefined" ? true : readStartupAnimation(),
);

function readStorageIntoSignal(event: StorageEvent): void {
  if (event.key !== null && event.key !== STARTUP_ANIMATION_STORAGE_KEY) return;
  setStartupAnimationShown(readStartupAnimation());
}

if (typeof window !== "undefined") {
  window.addEventListener("storage", readStorageIntoSignal);
  import.meta.hot?.dispose(() => {
    window.removeEventListener("storage", readStorageIntoSignal);
  });
}

export function startupLoadingScene(): "pile" | "quiet" {
  return startupAnimation() && !hostDrawsOnCpu() ? "pile" : "quiet";
}

export function useStartupAnimation(): () => boolean {
  return startupAnimation;
}

export function setStartupAnimation(on: boolean): void {
  try {
    if (on) window.localStorage.removeItem(STARTUP_ANIMATION_STORAGE_KEY);
    else window.localStorage.setItem(STARTUP_ANIMATION_STORAGE_KEY, "off");
  } catch {}
  setStartupAnimationShown(on);
}
