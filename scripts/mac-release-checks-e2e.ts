import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createCodeBotLogger } from "@codebot/logging";

const logger = createCodeBotLogger("mac-release-checks-e2e");
const ROOT = resolve(import.meta.dirname, "..");
const OUT = join(ROOT, ".codebot-build/mac-release-checks");
const REACHED_BUILD = "Missing ";
const home = mkdtempSync(join(tmpdir(), "mac-release-checks-"));
const repo = join(home, "repo");
const bin = join(home, "bin");
const script = join(repo, "scripts/release/mac-local.sh");
const results: { name: string; passed: boolean; detail?: string }[] = [];

function git(...args: string[]): string {
  const identity = ["-c", "user.name=Test", "-c", "user.email=test@example.test", "-c", "commit.gpgsign=false"];
  const result = spawnSync("git", [...identity, "-C", repo, ...args], { encoding: "utf8" });
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.trim();
}

function commit(text: string): string {
  writeFileSync(join(repo, "change.txt"), text);
  git("add", "-A");
  git("commit", "-q", "-m", text);
  return git("rev-parse", "HEAD");
}

function publish(testRuns: string, ...options: string[]) {
  const result = spawnSync("bash", [script, "--publish", "--no-notes", ...options], {
    encoding: "utf8",
    env: { HOME: home, OBC: join(home, "release"), PATH: `${bin}:${process.env.PATH ?? ""}`, TEST_RUNS: testRuns },
  });
  return { status: result.status, text: `${result.stdout}${result.stderr}` };
}

function check(name: string, action: () => void): void {
  try {
    action();
    results.push({ name, passed: true });
    logger.info(`ok: ${name}`);
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    results.push({ name, passed: false, detail });
    logger.error(`FAILED: ${name}: ${detail}`);
  }
}

try {
  mkdirSync(join(repo, "scripts/release"), { recursive: true });
  mkdirSync(join(repo, ".github/workflows"), { recursive: true });
  mkdirSync(bin);
  copyFileSync(join(ROOT, "scripts/release/mac-local.sh"), script);
  writeFileSync(join(repo, "package.json"), '{ "version": "1.2.0" }\n');
  writeFileSync(join(repo, ".github/workflows/release.yml"), "on:\n  workflow_dispatch:\npermissions:\n");
  const gh = join(bin, "gh");
  writeFileSync(
    gh,
    `#!/bin/bash
case "$*" in
  "release view --repo "*) echo v1.2.1 ;;
  "run list "*) echo 0 ;;
  *"/actions/runs?"*) [ "$TEST_RUNS" != offline ] || exit 1; printf '%s\\n' "$TEST_RUNS" ;;
  *"/releases?"*) echo v1.2.1 ;;
  *) echo "unexpected: gh $*" >&2; exit 1 ;;
esac
`,
  );
  chmodSync(gh, 0o755);
  const df = join(bin, "df");
  writeFileSync(df, "#!/bin/bash\nprintf 'Filesystem Size Used Available\\ntest 500 100 400\\n'\n");
  chmodSync(df, 0o755);
  spawnSync("git", ["init", "-q", "--bare", join(home, "remote.git")]);
  spawnSync("git", ["init", "-q", "-b", "main", repo]);
  git("remote", "add", "codebot", join(home, "remote.git"));
  const older = commit("older");
  commit("released");
  git("tag", "v1.2.1");
  const newer = commit("newer");
  git("push", "-q", "codebot", "main", "v1.2.1");
  git("tag", "-d", "v1.2.1");

  check("a commit without the newest release is refused", () => {
    const { status, text } = publish("", "--commit", older);
    assert.equal(status, 1);
    assert.match(text, /lacks the newest release v1\.2\.1/u);
    assert.ok(!text.includes(REACHED_BUILD), text);
  });
  check("a rollback goes on with a warning", () => {
    const { text } = publish(`Full test of ${older}`, "--commit", older, "--rollback");
    assert.match(text, /WARNING: rollback/u);
    assert.ok(text.includes(REACHED_BUILD), text);
  });
  check("a tested commit goes on without a warning", () => {
    const { text } = publish(`Test main-full on GitHub\n\nFull test of ${newer}`, "--commit", newer);
    assert.ok(!text.includes("WARNING"), text);
    assert.ok(text.includes(REACHED_BUILD), text);
  });
  for (const runs of [`Test part on GitHub\n\nPart test of ${newer}`, `Full test of ${older}`, "", "offline"]) {
    check(`one warning and no stop with the test runs "${runs.slice(0, 20)}"`, () => {
      const { text } = publish(runs, "--commit", newer);
      assert.equal(text.split("WARNING").length, 2, text);
      assert.ok(text.includes(REACHED_BUILD), text);
    });
  }
} finally {
  rmSync(home, { recursive: true, force: true });
}

mkdirSync(OUT, { recursive: true });
writeFileSync(join(OUT, "report.json"), `${JSON.stringify(results, null, 2)}\n`);
if (results.some(({ passed }) => !passed)) process.exit(1);
