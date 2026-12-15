import { spawn } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { z } from "zod";
import { developmentKeychainArguments, withoutElectronRuntimeFlags } from "./electron-spawn-env";

const RUN_LIMIT_MS = 180_000;
const projectRoot = dirname(dirname(fileURLToPath(import.meta.url)));
const buildRoot = await mkdtemp(join(tmpdir(), "codebot-live-page-previews-"));
const reportPath = join(projectRoot, ".codebot-build/live-page-previews/report.json");
const reportSchema = z.object({
  status: z.enum(["passed", "failed"]),
  checks: z.array(z.object({ name: z.string(), ok: z.boolean() })),
});

try {
  await mkdir(dirname(reportPath), { recursive: true });
  await writeFile(reportPath, `${JSON.stringify({ status: "failed", reason: "Electron did not finish." })}\n`);
  const entry = join(buildRoot, "harness.mjs");
  await bundle("scripts/live-page-previews-electron.ts", entry);
  await run(join(projectRoot, "node_modules/.bin/electron"), [
    ...(process.platform === "linux" ? ["--no-sandbox"] : []),
    ...developmentKeychainArguments(),
    entry,
    `--fixture-root=${buildRoot}`,
    `--report=${reportPath}`,
  ]);
  const report = reportSchema.parse(JSON.parse(await readFile(reportPath, "utf8")));
  const failed = report.checks.filter(({ ok }) => !ok).map(({ name }) => name);
  process.stdout.write(
    `${JSON.stringify({ status: report.status, checks: report.checks.length, failed, report: reportPath })}\n`,
  );
  if (report.status !== "passed") process.exitCode = 1;
} finally {
  await rm(buildRoot, { recursive: true, force: true });
}

function bundle(source: string, target: string): Promise<void> {
  return run(process.execPath, [
    "build",
    join(projectRoot, source),
    "--target=node",
    "--format=esm",
    "--external=electron",
    `--outfile=${target}`,
  ]);
}

function run(command: string, args: string[]): Promise<void> {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, {
      cwd: projectRoot,
      stdio: "inherit",
      env: withoutElectronRuntimeFlags(process.env),
    });
    const limit = setTimeout(() => child.kill("SIGKILL"), RUN_LIMIT_MS);
    child.once("error", reject);
    child.once("exit", (code, signal) => {
      clearTimeout(limit);
      if (code === 0) resolve();
      else reject(new Error(`A smoke process stopped (${code ?? signal}).`));
    });
  });
}
