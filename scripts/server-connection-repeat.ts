// Runs the fast server connection test many times in a row (default 20) and stops at the first failure.
// `bun scripts/server-connection-repeat.ts [count]`
import { spawnSync } from "node:child_process";
import { join } from "node:path";

const count = Number(process.argv[2] ?? "20");
const script = join(import.meta.dirname, "server-connection-e2e.ts");
for (let run = 1; run <= count; run += 1) {
  const started = Date.now();
  const result = spawnSync(process.execPath, [script], { stdio: "inherit", env: process.env });
  const seconds = Math.round((Date.now() - started) / 1000);
  process.stdout.write(`RUN ${run}/${count}: ${result.status === 0 ? "PASS" : "FAIL"} in ${seconds} s\n`);
  if (result.status !== 0) process.exit(1);
}
process.stdout.write(`ALL ${count} RUNS PASS\n`);
