import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { copyFile, realpath, rm, rmdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve, sep } from "node:path";
import {
  type AgentEvent,
  EXPLORER_CHECKPOINT_KINDS,
  EXPLORER_CHECKPOINT_LIMIT,
  type ExplorerCheckpoint,
  type ExplorerCheckpointKind,
  type ExplorerCheckpointList,
  type ExplorerCheckpointRestoreInput,
  type ExplorerCheckpointRestoreResult,
  type ExplorerGitState,
  type ExplorerScope,
  isExplorerCheckpointId,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { isPathInside } from "../../backend/path-containment";

const GIT_TIMEOUT_MS = 120_000;
const GIT_KILL_GRACE_MS = 2_000;
const REF_ROOT = "refs/codebot/checkpoints";
const FIELD = "\u001f";
const RECORD = "\u001e";
const CHECKPOINT_AUTHOR = { name: "CodeBot", email: "codebot@users.noreply.invalid" };

export interface ExplorerCheckpointDependencies {
  folders: (scope: ExplorerScope) => readonly string[];
  searchPath?: () => Promise<string | null>;
  command?: string;
}

export interface ExplorerCheckpointCapture {
  kind: Exclude<ExplorerCheckpointKind, "safety">;
  turnId: string | null;
  threadId: string | null;
}

interface GitResult {
  stdout: string;
  stderr: string;
  code: number;
}

interface RunOptions {
  env?: Record<string, string>;
  input?: string;
}

interface CheckpointRepository {
  top: string;
  pathspec: string;
  index: string;
  refs: string;
}

class CheckpointGitUnavailable extends Error {
  constructor(readonly state: Exclude<ExplorerGitState, "ready">) {
    super(state);
  }
}

function slashed(path: string): string {
  return sep === "/" ? path : path.split(sep).join("/");
}

function refSegment(agentId: string): string {
  return agentId.replace(/[^A-Za-z0-9_-]/gu, "_");
}

function checkpointId(createdAt: number, kind: ExplorerCheckpointKind): string {
  return `${String(createdAt).padStart(13, "0")}-${kind}-${randomBytes(4).toString("hex")}`;
}

function kindOf(value: string | undefined): ExplorerCheckpointKind | null {
  return EXPLORER_CHECKPOINT_KINDS.find((kind) => kind === value) ?? null;
}

function checkpointMessage(kind: ExplorerCheckpointKind, turnId: string | null, threadId: string | null): string {
  return ["CodeBot checkpoint", "", `kind: ${kind}`, `turn: ${turnId ?? ""}`, `thread: ${threadId ?? ""}`, ""].join(
    "\n",
  );
}

function parseCheckpoint(record: string, refs: string): ExplorerCheckpoint | null {
  const [refName = "", hash = "", body = ""] = record.split(FIELD);
  if (!refName.startsWith(refs)) return null;
  const id = refName.slice(refs.length);
  if (!isExplorerCheckpointId(id)) return null;
  const fields = new Map<string, string>();
  for (const line of body.split("\n")) {
    const split = line.indexOf(": ");
    if (split > 0) fields.set(line.slice(0, split), line.slice(split + 2).trim());
  }
  const kind = kindOf(fields.get("kind"));
  if (!kind) return null;
  return {
    id,
    hash,
    kind,
    createdAt: Number(id.slice(0, 13)),
    turnId: fields.get("turn") || null,
    threadId: fields.get("thread") || null,
  };
}

export function createExplorerCheckpoints({ folders, searchPath, command = "git" }: ExplorerCheckpointDependencies) {
  const queues = new Map<string, Promise<unknown>>();

  function serialized<Result>(key: string, work: () => Promise<Result>): Promise<Result> {
    const previous = queues.get(key) ?? Promise.resolve();
    const next = previous.then(work, work);
    const settled = next.catch(() => undefined);
    queues.set(key, settled);
    void settled.then(() => {
      if (queues.get(key) === settled) queues.delete(key);
    });
    return next;
  }

  async function run(cwd: string, args: readonly string[], options: RunOptions = {}): Promise<GitResult> {
    const path = (await searchPath?.()) ?? null;
    return new Promise((done, fail) => {
      const child = spawn(
        command,
        ["--no-optional-locks", "--literal-pathspecs", "-c", "core.quotepath=false", ...args],
        {
          cwd,
          windowsHide: true,
          env: {
            ...process.env,
            ...(path === null ? {} : { PATH: path }),
            GIT_TERMINAL_PROMPT: "0",
            GIT_ASKPASS: "",
            SSH_ASKPASS: "",
            GCM_INTERACTIVE: "never",
            LC_ALL: "C",
            ...options.env,
          },
        },
      );
      const stdout: Buffer[] = [];
      const stderr: Buffer[] = [];
      child.stdout.on("data", (chunk: Buffer) => stdout.push(chunk));
      child.stderr.on("data", (chunk: Buffer) => stderr.push(chunk));
      const timer = setTimeout(() => {
        child.kill("SIGTERM");
        setTimeout(() => {
          if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
        }, GIT_KILL_GRACE_MS).unref();
      }, GIT_TIMEOUT_MS);
      child.on("error", (error: NodeJS.ErrnoException) => {
        clearTimeout(timer);
        fail(error.code === "ENOENT" ? new CheckpointGitUnavailable("git-missing") : error);
      });
      child.on("close", (code) => {
        clearTimeout(timer);
        done({
          stdout: Buffer.concat(stdout).toString("utf8"),
          stderr: Buffer.concat(stderr).toString("utf8"),
          code: code ?? 1,
        });
      });
      child.stdin.on("error", () => undefined);
      child.stdin.end(options.input ?? "");
    });
  }

  async function output(cwd: string, args: readonly string[], options?: RunOptions): Promise<string> {
    const result = await run(cwd, args, options);
    if (result.code === 0) return result.stdout;
    const line = result.stderr.split(/\r?\n/u).find((text) => text.trim() !== "") ?? "";
    throw new Error(sourceText("error.explorer.gitFailed", { detail: line.replace(/^fatal: /u, "").slice(0, 500) }));
  }

  async function repository(scope: ExplorerScope): Promise<CheckpointRepository> {
    const folder = folders(scope)[0];
    if (!folder) throw new CheckpointGitUnavailable("not-repository");
    const real = await realpath(folder).catch(() => null);
    if (!real) throw new CheckpointGitUnavailable("not-repository");
    const probe = await run(real, ["rev-parse", "--show-toplevel", "--git-path", "index"]);
    if (probe.code !== 0) throw new CheckpointGitUnavailable("not-repository");
    const [topLine = "", indexLine = ""] = probe.stdout.split(/\r?\n/u);
    if (topLine === "" || indexLine === "") throw new CheckpointGitUnavailable("not-repository");
    const top = await realpath(topLine).catch(() => resolve(topLine));
    const inside = slashed(relative(top, real));
    return {
      top,
      pathspec: inside === "" ? "." : inside,
      index: resolve(real, indexLine),
      refs: `${REF_ROOT}/${refSegment(scope.agentId)}/`,
    };
  }

  async function withIndex<Result>(repo: CheckpointRepository, work: (env: Record<string, string>) => Promise<Result>) {
    const index = join(tmpdir(), `codebot-checkpoint-${randomBytes(8).toString("hex")}.index`);
    await copyFile(repo.index, index).catch(() => undefined);
    try {
      return await work({ GIT_INDEX_FILE: index });
    } finally {
      await rm(index, { force: true }).catch(() => undefined);
      await rm(`${index}.lock`, { force: true }).catch(() => undefined);
    }
  }

  async function readCheckpoints(repo: CheckpointRepository): Promise<ExplorerCheckpoint[]> {
    const text = await output(repo.top, [
      "for-each-ref",
      `--format=%(refname)%1f%(objectname)%1f%(contents:body)%1e`,
      repo.refs,
    ]);
    return text
      .split(RECORD)
      .map((record) => parseCheckpoint(record.replace(/^\n/u, ""), repo.refs))
      .filter((checkpoint): checkpoint is ExplorerCheckpoint => checkpoint !== null)
      .sort((first, second) => second.createdAt - first.createdAt || second.id.localeCompare(first.id));
  }

  async function prune(repo: CheckpointRepository): Promise<void> {
    const checkpoints = await readCheckpoints(repo);
    const stale = checkpoints.slice(EXPLORER_CHECKPOINT_LIMIT);
    if (stale.length === 0) return;
    const input = stale.map((checkpoint) => `delete ${repo.refs}${checkpoint.id}\n`).join("");
    await output(repo.top, ["update-ref", "--stdin"], { input });
  }

  async function snapshot(
    repo: CheckpointRepository,
    kind: ExplorerCheckpointKind,
    turnId: string | null,
    threadId: string | null,
  ): Promise<ExplorerCheckpoint> {
    const tree = await withIndex(repo, async (env) => {
      await output(repo.top, ["add", "-A", "--ignore-errors", "--", repo.pathspec], { env });
      return (await output(repo.top, ["write-tree"], { env })).trim();
    });
    const head = await run(repo.top, ["rev-parse", "--verify", "-q", "HEAD^{commit}"]);
    const parent = head.code === 0 ? head.stdout.trim() : null;
    const createdAt = Date.now();
    const env = {
      GIT_AUTHOR_NAME: CHECKPOINT_AUTHOR.name,
      GIT_AUTHOR_EMAIL: CHECKPOINT_AUTHOR.email,
      GIT_COMMITTER_NAME: CHECKPOINT_AUTHOR.name,
      GIT_COMMITTER_EMAIL: CHECKPOINT_AUTHOR.email,
    };
    const hash = (
      await output(repo.top, ["commit-tree", tree, ...(parent ? ["-p", parent] : []), "-F", "-"], {
        env,
        input: checkpointMessage(kind, turnId, threadId),
      })
    ).trim();
    const id = checkpointId(createdAt, kind);
    await output(repo.top, ["update-ref", `${repo.refs}${id}`, hash]);
    await prune(repo);
    return { id, hash, kind, createdAt, turnId, threadId };
  }

  async function capture(scope: ExplorerScope, input: ExplorerCheckpointCapture): Promise<ExplorerCheckpoint | null> {
    let repo: CheckpointRepository;
    try {
      repo = await repository(scope);
    } catch (error) {
      if (error instanceof CheckpointGitUnavailable) return null;
      throw error;
    }
    return serialized(repo.top, () => snapshot(repo, input.kind, input.turnId, input.threadId));
  }

  async function list(scope: ExplorerScope): Promise<ExplorerCheckpointList> {
    try {
      const repo = await repository(scope);
      return { state: "ready", root: repo.top, checkpoints: await readCheckpoints(repo) };
    } catch (error) {
      if (error instanceof CheckpointGitUnavailable) return { state: error.state, root: null, checkpoints: [] };
      throw error;
    }
  }

  async function removeEmptyParents(top: string, path: string): Promise<void> {
    let folder = dirname(path);
    while (isPathInside(top, folder) && relative(top, folder) !== "") {
      const removed = await rmdir(folder).then(
        () => true,
        () => false,
      );
      if (!removed) return;
      folder = dirname(folder);
    }
  }

  async function restoreTo(
    repo: CheckpointRepository,
    target: ExplorerCheckpoint,
  ): Promise<ExplorerCheckpointRestoreResult> {
    const safety = await snapshot(repo, "safety", null, null);
    const changes = await output(repo.top, [
      "diff-tree",
      "-r",
      "-z",
      "--no-renames",
      "--name-status",
      target.hash,
      safety.hash,
      "--",
      repo.pathspec,
    ]);
    const fields = changes.split("\0").filter((field) => field !== "");
    const removed: string[] = [];
    const restored: string[] = [];
    for (let index = 0; index + 1 < fields.length; index += 2) {
      const status = fields[index] ?? "";
      const path = fields[index + 1] ?? "";
      if (status.startsWith("A")) removed.push(path);
      else restored.push(path);
    }
    for (const path of removed) {
      const absolute = resolve(repo.top, path);
      if (!isPathInside(repo.top, absolute)) continue;
      await rm(absolute, { force: true });
      await removeEmptyParents(repo.top, absolute);
    }
    if (restored.length > 0) {
      await withIndex(repo, (env) =>
        output(repo.top, ["checkout", target.hash, "--pathspec-from-file=-", "--pathspec-file-nul"], {
          env,
          input: `${restored.join("\0")}\0`,
        }),
      );
    }
    return { restored: target, safety, changedFiles: removed.length + restored.length };
  }

  async function restore(input: ExplorerCheckpointRestoreInput): Promise<ExplorerCheckpointRestoreResult> {
    let repo: CheckpointRepository;
    try {
      repo = await repository(input.scope);
    } catch (error) {
      if (error instanceof CheckpointGitUnavailable)
        throw new Error(sourceText("error.explorer.checkpointNoRepository"));
      throw error;
    }
    return serialized(repo.top, async () => {
      const target = (await readCheckpoints(repo)).find((checkpoint) => checkpoint.id === input.id);
      if (!target) throw new Error(sourceText("error.explorer.checkpointMissing"));
      return restoreTo(repo, target);
    });
  }

  return { capture, list, restore };
}

export type ExplorerCheckpoints = ReturnType<typeof createExplorerCheckpoints>;

function turnCheckpointKind(event: AgentEvent): ExplorerCheckpointCapture["kind"] | null {
  if (event.type === "turn-started") return "turn-start";
  if (event.type === "turn-completed" && !event.continues) return "turn-end";
  return null;
}

export function captureTurnCheckpoint(
  checkpoints: Pick<ExplorerCheckpoints, "capture">,
  event: AgentEvent,
  failed: (error: unknown) => void,
): void {
  const kind = turnCheckpointKind(event);
  if (kind === null || (event.type !== "turn-started" && event.type !== "turn-completed")) return;
  void checkpoints
    .capture({ agentId: event.agentId }, { kind, turnId: event.turnId, threadId: event.threadId })
    .catch(failed);
}
