export const ELECTRON_RUNTIME_ENV_KEYS = ["ELECTRON_RUN_AS_NODE", "ELECTRON_EXTRA_LAUNCH_ARGS"] as const;

/** Set to `1` to let a development or test launch use the real macOS Keychain (it can show a password prompt). */
export const DEV_SYSTEM_KEYCHAIN_ENV = "CODEBOT_DEV_SYSTEM_KEYCHAIN";

export function withoutElectronRuntimeFlags(environment: NodeJS.ProcessEnv): NodeJS.ProcessEnv {
  const child = { ...environment };
  for (const key of ELECTRON_RUNTIME_ENV_KEYS) delete child[key];
  return child;
}

/**
 * The Electron switches of a development or test launch that keep it away from the user's Keychain. On macOS,
 * Electron's `safeStorage` and the cookie store ask the Keychain for "<app name> Safe Storage"; that shows a password
 * dialog and blocks the main process until a person answers. `--use-mock-keychain` gives Chromium's fixed test key in
 * its place, so no dialog shows and no real item is read or made. Packaged apps never get it.
 * (`ELECTRON_EXTRA_LAUNCH_ARGS` does not work: Electron does not read it, and `withoutElectronRuntimeFlags` removes it.)
 */
export function developmentKeychainArguments(
  platform: NodeJS.Platform = process.platform,
  environment: NodeJS.ProcessEnv = process.env,
): string[] {
  if (platform !== "darwin" || environment[DEV_SYSTEM_KEYCHAIN_ENV] === "1") return [];
  return ["--use-mock-keychain"];
}
