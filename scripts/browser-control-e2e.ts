import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { z } from "zod";
import { configureBrowserGate } from "../src/backend/agent/browser-gate";
import { toolCatalogNames, visibleDynamicTools } from "../src/backend/agent/tool-catalog";
import { claudeBrowserTools } from "../src/backend/claude-client";
import { developmentKeychainArguments, withoutElectronRuntimeFlags } from "./electron-spawn-env";

const PROCESS_DEADLINE_MS = 180_000;
const projectRoot = dirname(dirname(fileURLToPath(import.meta.url)));
const reportPath = join(projectRoot, ".codebot-build/browser-control-e2e/report.json");
const fixtureRoot = await mkdtemp(join(tmpdir(), "codebot-browser-control-"));
await mkdir(dirname(reportPath), { recursive: true });
await rm(reportPath, { force: true });

const listed = (provider: "claude" | "codex" | "kimi" | "antigravity") => ({
  namespaces: visibleDynamicTools(provider).map((namespace) => namespace.name),
  catalog: toolCatalogNames(provider).includes("codebot_browser"),
});
const claudeTools = () => claudeBrowserTools(async () => ({ content: [] })).length;

try {
  for (const provider of ["claude", "codex", "kimi", "antigravity"] as const) {
    configureBrowserGate(() => true);
    assert.deepEqual(listed(provider), { namespaces: ["codebot", "codebot_browser"], catalog: true });
    assert.ok(claudeTools() > 0);
    configureBrowserGate(() => false);
    assert.deepEqual(listed(provider), { namespaces: ["codebot"], catalog: false });
    assert.equal(claudeTools(), 0);
  }
  const entry = join(dirname(reportPath), "browser-control.mjs");
  await run(process.execPath, [
    "build",
    join(projectRoot, "scripts/browser-control-electron.ts"),
    "--target=node",
    "--format=esm",
    "--external=electron",
    "--external=quickjs-emscripten-core",
    "--external=@jitl/quickjs-wasmfile-release-sync",
    `--outfile=${entry}`,
  ]);
  await run(
    join(projectRoot, "node_modules/.bin/electron"),
    [
      ...(process.platform === "linux" ? ["--no-sandbox"] : []),
      ...developmentKeychainArguments(),
      entry,
      `--fixture-root=${fixtureRoot}`,
      `--report-path=${reportPath}`,
    ],
    true,
  );
  const report = z
    .object({ status: z.literal("passed"), cases: z.array(z.string()).length(15) })
    .parse(JSON.parse(await readFile(reportPath, "utf8")));
  const cases = ["with the switch off, no provider gets the browser tools", ...report.cases];
  await writeFile(reportPath, `${JSON.stringify({ status: report.status, cases }, null, 2)}\n`);
  process.stdout.write(`${JSON.stringify({ status: report.status, cases: cases.length, report: reportPath })}\n`);
} finally {
  await rm(fixtureRoot, { recursive: true, force: true });
}

async function run(command: string, args: string[], electron = false): Promise<void> {
  await new Promise<void>((resolve, reject) => {
    const child = spawn(command, args, {
      cwd: projectRoot,
      stdio: "inherit",
      env: electron ? withoutElectronRuntimeFlags(process.env) : process.env,
    });
    const deadline = setTimeout(() => child.kill("SIGKILL"), PROCESS_DEADLINE_MS);
    child.once("error", (error) => {
      clearTimeout(deadline);
      reject(error);
    });
    child.once("exit", (code) => {
      clearTimeout(deadline);
      if (code === 0) resolve();
      else reject(new Error(`Browser control fixture process failed (${code}).`));
    });
  });
}
