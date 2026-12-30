import { AMBIENT_MOTION_PAUSED_ATTRIBUTE, AmbientMotion } from "@codebot/ui/ambient-motion";
import type { JSX } from "@solidjs/web";
import { createEffect, createMemo, createSignal, onSettled } from "solid-js";
import { useStillMotion } from "./motion-preference";
import { usePlatform } from "./platform";

const UNUSED_AFTER_MS = 30_000;
const USE_EVENTS = ["pointermove", "pointerdown", "keydown", "wheel"] as const;

export function WindowAmbientMotion(props: { children: JSX.Element }): JSX.Element {
  const platform = usePlatform();
  if (platform.landingPreview) return props.children;
  const [pointerOn, setPointerOn] = createSignal(false);
  const stillMotion = useStillMotion();
  const [unused, setUnused] = createSignal(false);
  const allowed = createMemo(() => (platform.appFocused() || pointerOn()) && !(stillMotion() && unused()));

  onSettled(() => {
    const move = () => setPointerOn(true);
    const leaveWindow = (event: PointerEvent) => {
      if (event.relatedTarget === null) setPointerOn(false);
    };
    const forget = () => setPointerOn(false);
    const forgetWhenHidden = () => {
      if (document.hidden) forget();
    };
    document.addEventListener("pointermove", move, { passive: true });
    document.addEventListener("pointerout", leaveWindow);
    document.addEventListener("visibilitychange", forgetWhenHidden);
    window.addEventListener("blur", forget);
    return () => {
      document.removeEventListener("pointermove", move);
      document.removeEventListener("pointerout", leaveWindow);
      document.removeEventListener("visibilitychange", forgetWhenHidden);
      window.removeEventListener("blur", forget);
    };
  });

  createEffect(stillMotion, (still) => {
    if (!still) return;
    let timer: number | undefined;
    const use = () => {
      window.clearTimeout(timer);
      setUnused(false);
      timer = window.setTimeout(() => setUnused(true), UNUSED_AFTER_MS);
    };
    use();
    for (const type of USE_EVENTS) document.addEventListener(type, use, { capture: true, passive: true });
    return () => {
      window.clearTimeout(timer);
      for (const type of USE_EVENTS) document.removeEventListener(type, use, { capture: true });
    };
  });

  createEffect(allowed, (on) => {
    document.documentElement.toggleAttribute(AMBIENT_MOTION_PAUSED_ATTRIBUTE, !on);
    return () => document.documentElement.removeAttribute(AMBIENT_MOTION_PAUSED_ATTRIBUTE);
  });

  return <AmbientMotion when={allowed() && !stillMotion()}>{props.children}</AmbientMotion>;
}
