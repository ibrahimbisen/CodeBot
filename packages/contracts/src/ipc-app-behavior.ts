export const QUIT_GUARDS = ["working", "always", "never"] as const;
export type QuitGuard = (typeof QUIT_GUARDS)[number];
export const DEFAULT_QUIT_GUARD: QuitGuard = "always";

export interface AppBehaviorPreference {
  launchAtLogin: boolean | null;
  keepRunningInBackground: boolean | null;
  keepAwake: boolean | null;
  keepAwakeOnBattery: boolean | null;
  keepAwakeLidClosed: boolean | null;
  quitGuard: QuitGuard | null;
  restartAfterCrash: boolean | null;
  backgroundEngine: boolean | null;
}

export interface AppBehaviorPreferenceChange {
  launchAtLogin?: boolean;
  keepRunningInBackground?: boolean;
  keepAwake?: boolean;
  keepAwakeOnBattery?: boolean;
  keepAwakeLidClosed?: boolean;
  quitGuard?: QuitGuard;
  restartAfterCrash?: boolean;
  backgroundEngine?: boolean;
}
