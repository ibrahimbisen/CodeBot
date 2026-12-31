import type { JSX } from "@solidjs/web";
import { createContext, useContext } from "solid-js";
import { STILL_MOTION_ATTRIBUTE } from "./document-rendering";

const AmbientMotionContext = createContext<() => boolean>(() => true);

export const AMBIENT_MOTION_PAUSED_ATTRIBUTE = "data-codebot-ambient-motion-paused";

export function AmbientMotion(props: { when: boolean; children: JSX.Element }): JSX.Element {
  return <AmbientMotionContext value={() => props.when}>{props.children}</AmbientMotionContext>;
}

export function useAmbientMotion(): () => boolean {
  return useContext(AmbientMotionContext);
}

export function documentRests(): boolean {
  const root = document.documentElement;
  return root.hasAttribute(STILL_MOTION_ATTRIBUTE) && root.hasAttribute(AMBIENT_MOTION_PAUSED_ATTRIBUTE);
}
