import { spawn } from "node:child_process";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { createCodeBotLogger } from "@codebot/logging";
import { cliSpawnTarget } from "../src/backend/cli";
import { developmentKeychainArguments, withoutElectronRuntimeFlags } from "./electron-spawn-env";
import { resolvePackageBin } from "./package-bin";

const logger = createCodeBotLogger("preview");

const projectRoot = dirname(dirname(fileURLToPath(import.meta.url)));
const executable = resolvePackageBin(projectRoot, "electron-vite");
const userArguments = process.argv.slice(2);
// electron-vite gives the arguments after `--` to Electron: no Keychain prompt on macOS.
const keychainArguments = developmentKeychainArguments();
const electronArguments =
  keychainArguments.length === 0 ? [] : userArguments.includes("--") ? keychainArguments : ["--", ...keychainArguments];
const target = cliSpawnTarget(executable, ["preview", ...userArguments, ...electronArguments]);
const child = spawn(target.command, target.args, {
  cwd: projectRoot,
  env: { ...withoutElectronRuntimeFlags(process.env), CODEBOT_APP_VARIANT: "preview" },
  stdio: "inherit",
  shell: false,
  windowsVerbatimArguments: target.windowsVerbatimArguments,
});

child.once("error", (error) => {
  logger.error("Could not start electron-vite preview:", error.message);
  process.exitCode = 1;
});
child.once("exit", (code, signal) => {
  if (signal) {
    process.exitCode = 1;
    return;
  }
  process.exitCode = code ?? 0;
});
