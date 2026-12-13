import { execFile } from "node:child_process";
import { lstat, readdir, readFile, stat } from "node:fs/promises";
import { join, relative, resolve, sep } from "node:path";
import {
  EXPLORER_LIMITS,
  type ExplorerGitBranch,
  type ExplorerGitChange,
  type ExplorerGitCommit,
  type ExplorerGitCommitFile,
  type ExplorerGitCommitFiles,
  type ExplorerGitCommitInput,
  type ExplorerGitDiff,
  type ExplorerGitDiffInput,
  type ExplorerGitFile,
  type ExplorerGitInput,
  type ExplorerGitLog,
  type ExplorerGitLogInput,
  type ExplorerGitState,
  type ExplorerGitStatus,
  type ExplorerGitStatusInput,
  type ExplorerRoot,
  type ExplorerScope,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { isPathInside } from "../../backend/path-containment";
import { createExplorerGitActions } from "./explorer-git-actions";
import { ExplorerRefused, isMissing, resolveInside, resolveNearest } from "./explorer-paths";
import { decodeText } from "./explorer-text";

const GIT_TIMEOUT_MS = 20_000;
const GIT_PROBE_TIMEOUT_MS = 8_000;
const GIT_REFS_TIMEOUT_MS = 4_000;
const SLOW_REFS_PAUSE_MS = 10 * 60_000;
const GIT_KILL_GRACE_MS = 2_000;
const DISCOVERY_BUDGET_MS = 1_500;
const DISCOVERY_DEPTH = 2;
const DISCOVERY_FOLDERS = 400;
const DISCOVERY_BATCH = 16;
const DISCOVERY_SKIPPED = new Set(["node_modules"]);
const CLOUD_FOLDER = /[\\/]Library[\\/](?:CloudStorage|Mobile Documents)[\\/]/u;
const GIT_SETTINGS = [
  "-c",
  "core.fsmonitor=false",
  "-c",
  "core.quotepath=false",
  "-c",
  "core.trustctime=false",
  "-c",
  "core.checkStat=minimal",
];
const ALL_BRANCHES = ["--branches", "--remotes", "--tags", "HEAD"];
const GIT_OUTPUT_BYTES = 32 * 1_024 * 1_024;
const BINARY_SNIFF_BYTES = 8_000;
const FIELD = "\u001f";
const BINARY = Symbol("binary");

export interface ExplorerGitDependencies {
  roots: (scope: ExplorerScope) => Promise<ExplorerRoot[]>;
  searchPath?: () => Promise<string | null>;
  command?: string;
  timeoutMs?: number;
}

class GitUnavailable extends Error {
  constructor(
    readonly state: Exclude<ExplorerGitState, "ready">,
    readonly repositories: readonly string[] = [],
  ) {
    super(state);
  }
}

class GitOutputTooLarge extends Error {}

class GitTimedOut extends Error {}

interface GitResult {
  stdout: Buffer;
  stderr: string;
  code: number;
}

interface Repository {
  root: string;
  folder: string;
  top: string;
  repositories: string[];
}

interface RunOptions {
  maxBuffer?: number;
  timeout?: number;
  limit?: number;
}

function gitText(value: string): string {
  return value.length > EXPLORER_LIMITS.gitText ? `${value.slice(0, EXPLORER_LIMITS.gitText - 1)}…` : value;
}

function repositoryList(repositories: readonly string[]): { repositories?: string[] } {
  return repositories.length > 0 ? { repositories: [...repositories] } : {};
}

function slashed(path: string): string {
  return sep === "/" ? path : path.split(sep).join("/");
}

function samePath(first: string, second: string): boolean {
  return relative(first, second) === "";
}

function isCloudFolder(path: string): boolean {
  return CLOUD_FOLDER.test(path);
}

function beforeDeadline<Value>(work: Promise<Value>, deadline: number): Promise<Value | null> {
  const left = deadline - Date.now();
  if (left <= 0) return Promise.resolve(null);
  return new Promise((done) => {
    const timer = setTimeout(() => done(null), left);
    work.then(
      (value) => {
        clearTimeout(timer);
        done(value);
      },
      () => {
        clearTimeout(timer);
        done(null);
      },
    );
  });
}

async function subfolders(folder: string): Promise<string[]> {
  const entries = await readdir(folder, { withFileTypes: true });
  return entries
    .filter((entry) => entry.isDirectory() && !entry.name.startsWith(".") && !DISCOVERY_SKIPPED.has(entry.name))
    .map((entry) => join(folder, entry.name))
    .sort();
}

async function hasGitEntry(folder: string): Promise<boolean> {
  try {
    await lstat(join(folder, ".git"));
    return true;
  } catch {
    return false;
  }
}

async function findGitRepositories(root: string, budgetMs = DISCOVERY_BUDGET_MS): Promise<string[]> {
  const deadline = Date.now() + budgetMs;
  const found: string[] = [];
  let level = [root];
  for (let depth = 1; depth <= DISCOVERY_DEPTH && found.length === 0 && level.length > 0; depth += 1) {
    const next: string[] = [];
    for (const folder of level) {
      if (next.length >= DISCOVERY_FOLDERS) break;
      const children = await beforeDeadline(subfolders(folder), deadline);
      if (children === null) break;
      next.push(...children.slice(0, DISCOVERY_FOLDERS - next.length));
    }
    for (let at = 0; at < next.length && found.length < EXPLORER_LIMITS.gitRepositories; at += DISCOVERY_BATCH) {
      const batch = next.slice(at, at + DISCOVERY_BATCH);
      const marked = await beforeDeadline(Promise.all(batch.map(hasGitEntry)), deadline);
      if (marked === null) break;
      batch.forEach((folder, index) => {
        if (marked[index]) found.push(folder);
      });
    }
    level = next;
  }
  return found.slice(0, EXPLORER_LIMITS.gitRepositories);
}

function isBinary(bytes: Uint8Array): boolean {
  return bytes.subarray(0, BINARY_SNIFF_BYTES).includes(0);
}

function changeFromCode(code: string): ExplorerGitChange | null {
  switch (code) {
    case "A":
    case "C":
      return "added";
    case "M":
    case "T":
      return "modified";
    case "D":
      return "deleted";
    case "R":
      return "renamed";
    case "U":
      return "conflicted";
    default:
      return null;
  }
}

function parseGitStatus(output: string, top: string): { branch: ExplorerGitBranch; files: ExplorerGitFile[] } {
  const branch: ExplorerGitBranch = { name: null, head: null, upstream: null, ahead: 0, behind: 0 };
  const files: ExplorerGitFile[] = [];
  const records = output.split("\0");
  const fileAt = (
    relativePath: string,
    index: ExplorerGitChange | null,
    worktree: ExplorerGitChange | null,
    originalPath: string | null = null,
  ): ExplorerGitFile => {
    const directory = relativePath.endsWith("/");
    const clean = directory ? relativePath.slice(0, -1) : relativePath;
    return {
      path: join(top, ...clean.split("/")),
      relativePath: clean,
      index,
      worktree,
      originalPath: originalPath === null ? null : join(top, ...originalPath.split("/")),
      directory,
    };
  };
  for (let at = 0; at < records.length; at += 1) {
    const record = records[at] ?? "";
    if (record.startsWith("# branch.oid ")) {
      const oid = record.slice("# branch.oid ".length);
      branch.head = oid === "(initial)" ? null : oid.slice(0, 12);
    } else if (record.startsWith("# branch.head ")) {
      const name = record.slice("# branch.head ".length);
      branch.name = name === "(detached)" ? null : gitText(name);
    } else if (record.startsWith("# branch.upstream ")) {
      branch.upstream = gitText(record.slice("# branch.upstream ".length));
    } else if (record.startsWith("# branch.ab ")) {
      const match = /^\+(\d+) -(\d+)$/u.exec(record.slice("# branch.ab ".length));
      branch.ahead = Number(match?.[1] ?? 0);
      branch.behind = Number(match?.[2] ?? 0);
    } else if (record.startsWith("1 ")) {
      const parts = record.split(" ");
      const path = parts.slice(8).join(" ");
      const state = parts[1] ?? "..";
      files.push(fileAt(path, changeFromCode(state.charAt(0)), changeFromCode(state.charAt(1))));
    } else if (record.startsWith("2 ")) {
      const parts = record.split(" ");
      const path = parts.slice(9).join(" ");
      const state = parts[1] ?? "..";
      const original = records[at + 1] ?? "";
      at += 1;
      files.push(fileAt(path, changeFromCode(state.charAt(0)), changeFromCode(state.charAt(1)), original));
    } else if (record.startsWith("u ")) {
      files.push(fileAt(record.split(" ").slice(10).join(" "), "conflicted", "conflicted"));
    } else if (record.startsWith("? ")) {
      files.push(fileAt(record.slice(2), null, "untracked"));
    } else if (record.startsWith("! ")) {
      files.push(fileAt(record.slice(2), null, "ignored"));
    }
  }
  return { branch, files };
}

function parseRefs(text: string): string[] {
  return text
    .split(", ")
    .map((ref) => gitText(ref.trim()))
    .filter(Boolean)
    .slice(0, EXPLORER_LIMITS.gitRefs);
}

function parseGitRefs(output: string): Map<string, string[]> {
  const refs = new Map<string, string[]>();
  for (const record of output.split("\0")) {
    const [hash, text] = record.replace(/^\n+/u, "").split(FIELD);
    if (hash && text) refs.set(hash, parseRefs(text));
  }
  return refs;
}

function parseGitLog(output: string): ExplorerGitCommit[] {
  const commits: ExplorerGitCommit[] = [];
  for (const record of output.split("\0")) {
    const [hash, shortHash, author, seconds, refs, parents, ...subject] = record.replace(/^\n+/u, "").split(FIELD);
    if (!hash || !shortHash || seconds === undefined || refs === undefined || parents === undefined) continue;
    commits.push({
      hash,
      shortHash,
      subject: gitText(subject.join(FIELD)),
      author: gitText(author ?? ""),
      authoredAt: Number(seconds) * 1_000,
      refs: parseRefs(refs),
      parents: parents.split(" ").filter(Boolean).slice(0, EXPLORER_LIMITS.gitParents),
    });
  }
  return commits;
}

function parseGitNameStatus(output: string, top: string): ExplorerGitCommitFile[] {
  const files: ExplorerGitCommitFile[] = [];
  const records = output.split("\0");
  const absolute = (path: string) => join(top, ...path.split("/"));
  for (let at = 0; at < records.length; at += 1) {
    const code = records[at] ?? "";
    if (code === "") continue;
    const kind = code.charAt(0);
    if (kind === "R" || kind === "C") {
      const original = records[at + 1] ?? "";
      const path = records[at + 2] ?? "";
      at += 2;
      if (path === "") continue;
      files.push({
        path: absolute(path),
        relativePath: path,
        change: kind === "R" ? "renamed" : "added",
        originalPath: kind === "R" ? absolute(original) : null,
      });
      continue;
    }
    const path = records[at + 1] ?? "";
    at += 1;
    if (path === "") continue;
    files.push({
      path: absolute(path),
      relativePath: path,
      change: changeFromCode(kind) ?? "modified",
      originalPath: null,
    });
  }
  return files;
}

export function createExplorerGit({
  roots,
  searchPath,
  command = "git",
  timeoutMs = GIT_TIMEOUT_MS,
}: ExplorerGitDependencies) {
  const slowRefs = new Map<string, number>();
  async function run(cwd: string, args: readonly string[], options: RunOptions = {}): Promise<GitResult> {
    const path = (await searchPath?.()) ?? null;
    return new Promise((done, fail) => {
      let settled = false;
      const settle = (action: () => void) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        action();
      };
      const child = execFile(
        command,
        ["--no-optional-locks", ...GIT_SETTINGS, ...args],
        {
          cwd,
          encoding: "buffer",
          maxBuffer: options.maxBuffer ?? GIT_OUTPUT_BYTES,
          windowsHide: true,
          env: {
            ...process.env,
            ...(path === null ? {} : { PATH: path }),
            GIT_OPTIONAL_LOCKS: "0",
            GIT_TERMINAL_PROMPT: "0",
            GIT_ASKPASS: "",
            SSH_ASKPASS: "",
            GCM_INTERACTIVE: "never",
            LC_ALL: "C",
          },
        },
        (error, stdout, stderr) =>
          settle(() => {
            const message = stderr.toString("utf8");
            if (!error) done({ stdout, stderr: message, code: 0 });
            else if (error.code === "ENOENT") fail(new GitUnavailable("git-missing"));
            else if (error.code === "ERR_CHILD_PROCESS_STDIO_MAXBUFFER") fail(new GitOutputTooLarge());
            else if (typeof error.code === "number") done({ stdout, stderr: message, code: error.code });
            else fail(error);
          }),
      );
      const timer = setTimeout(
        () => {
          child.kill("SIGTERM");
          setTimeout(() => {
            if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
          }, GIT_KILL_GRACE_MS).unref();
          settle(() => fail(timedOut(cwd)));
        },
        options.limit ?? Math.min(options.timeout ?? timeoutMs, timeoutMs),
      );
    });
  }

  function timedOut(cwd: string): GitTimedOut {
    return new GitTimedOut(
      sourceText(isCloudFolder(cwd) ? "error.explorer.gitCloudTimeout" : "error.explorer.gitTimeout"),
    );
  }

  function failure(result: GitResult): Error {
    if (/not a git repository/iu.test(result.stderr)) return new GitUnavailable("not-repository");
    const line = result.stderr.split(/\r?\n/u).find((text) => text.trim() !== "") ?? "";
    return new Error(sourceText("error.explorer.gitFailed", { detail: gitText(line.replace(/^fatal: /u, "")) }));
  }

  async function output(cwd: string, args: readonly string[]): Promise<string> {
    const result = await run(cwd, args);
    if (result.code !== 0) throw failure(result);
    return result.stdout.toString("utf8");
  }

  async function topLevel(folder: string): Promise<string | null> {
    const result = await run(folder, ["rev-parse", "--show-toplevel"], { timeout: GIT_PROBE_TIMEOUT_MS });
    if (result.code !== 0) {
      const error = failure(result);
      if (error instanceof GitUnavailable) return null;
      throw error;
    }
    const top = result.stdout.toString("utf8").replace(/\r?\n$/u, "");
    return top === "" ? null : resolve(top);
  }

  async function chosenFolder(scope: ExplorerScope, root: string, wanted: string): Promise<string> {
    const { real } = await resolveInside(await roots(scope), wanted);
    if (!isPathInside(root, real) || samePath(root, real)) {
      throw new ExplorerRefused("outside", sourceText("error.explorer.outside"));
    }
    return real;
  }

  async function repository(input: ExplorerGitInput, discover = false): Promise<Repository> {
    const allowed = await roots(input.scope);
    const { real } = await resolveInside(allowed, input.root);
    if (!allowed.some((root) => root.path === real)) {
      throw new ExplorerRefused("outside", sourceText("error.explorer.outside"));
    }
    const own = await topLevel(real);
    if (own !== null) return { root: real, folder: real, top: own, repositories: [] };
    const repositories = discover ? await findGitRepositories(real) : [];
    const folder = discover
      ? (repositories.find((candidate) => candidate === input.repository) ?? repositories[0])
      : input.repository === undefined
        ? undefined
        : await chosenFolder(input.scope, real, input.repository);
    const top = folder === undefined ? null : await topLevel(folder);
    if (folder === undefined || top === null || !samePath(top, folder)) {
      throw new GitUnavailable("not-repository", repositories);
    }
    return { root: real, folder, top, repositories };
  }

  async function guarded<Result>(
    read: () => Promise<Result>,
    unavailable: (state: ExplorerGitState, repositories: readonly string[]) => Result,
  ) {
    try {
      return await read();
    } catch (error) {
      if (error instanceof GitUnavailable) return unavailable(error.state, error.repositories);
      throw error;
    }
  }

  async function blob(repo: Repository, revision: string, path: string): Promise<Buffer | null | "too-large"> {
    const object = `${revision}:${slashed(relative(repo.top, path))}`;
    try {
      const result = await run(repo.top, ["cat-file", "blob", object], { maxBuffer: EXPLORER_LIMITS.gitDiffBytes });
      return result.code === 0 ? result.stdout : null;
    } catch (error) {
      if (error instanceof GitOutputTooLarge) return "too-large";
      throw error;
    }
  }

  async function workingFile(path: string): Promise<Buffer | null | "too-large"> {
    try {
      const stats = await stat(path);
      if (!stats.isFile()) return null;
      if (stats.size > EXPLORER_LIMITS.gitDiffBytes) return "too-large";
      return await readFile(path);
    } catch (error) {
      if (isMissing(error)) return null;
      throw error;
    }
  }

  async function commitRefs(repo: Repository, range: readonly string[]): Promise<Map<string, string[]>> {
    if ((slowRefs.get(repo.top) ?? 0) > Date.now()) return new Map();
    try {
      const result = await run(
        repo.folder,
        ["log", "-z", "--no-show-signature", "--no-color", `--pretty=tformat:%H${FIELD}%D`, ...range],
        { timeout: GIT_REFS_TIMEOUT_MS },
      );
      slowRefs.delete(repo.top);
      return result.code === 0 ? parseGitRefs(result.stdout.toString("utf8")) : new Map();
    } catch (error) {
      if (error instanceof GitTimedOut) slowRefs.set(repo.top, Date.now() + SLOW_REFS_PAUSE_MS);
      return new Map();
    }
  }

  async function parents(repo: Repository, hash: string): Promise<string[]> {
    const line = await output(repo.top, ["rev-list", "--parents", "-n", "1", hash, "--"]);
    return line.trim().split(" ").slice(1);
  }

  async function status(input: ExplorerGitStatusInput): Promise<ExplorerGitStatus> {
    return guarded<ExplorerGitStatus>(
      async () => {
        const repo = await repository(input, true);
        const text = await output(repo.folder, [
          "status",
          "--porcelain=v2",
          "-z",
          "--branch",
          "--untracked-files=normal",
          input.ignored ? "--ignored=matching" : "--ignored=no",
          "--",
          ".",
        ]);
        const parsed = parseGitStatus(text, repo.top);
        const files = parsed.files.filter((file) => isPathInside(repo.folder, file.path));
        return {
          state: "ready",
          root: repo.root,
          repository: repo.top,
          branch: parsed.branch,
          files: files.slice(0, EXPLORER_LIMITS.gitFiles),
          truncated: files.length > EXPLORER_LIMITS.gitFiles,
          ...repositoryList(repo.repositories),
        };
      },
      (state, repositories) => ({
        state,
        root: input.root,
        repository: null,
        branch: null,
        files: [],
        truncated: false,
        ...repositoryList(repositories),
      }),
    );
  }

  function logRange(repo: Repository, input: ExplorerGitLogInput, allBranches: boolean): string[] {
    return [
      "--date-order",
      "--parents",
      `--skip=${input.skip}`,
      `--max-count=${input.limit + 1}`,
      ...(allBranches ? ALL_BRANCHES : []),
      ...(samePath(repo.folder, repo.top) ? [] : ["--", "."]),
    ];
  }

  function readLog(repo: Repository, range: readonly string[], timeout?: number): Promise<GitResult> {
    return run(
      repo.folder,
      [
        "log",
        "-z",
        "--no-show-signature",
        "--no-color",
        "--no-decorate",
        `--pretty=tformat:%H${FIELD}%h${FIELD}%an${FIELD}%at${FIELD}${FIELD}%P${FIELD}%s`,
        ...range,
      ],
      timeout === undefined ? {} : { timeout },
    );
  }

  async function allBranchesLog(repo: Repository, input: ExplorerGitLogInput): Promise<GitResult | null> {
    if (!input.allBranches || (slowRefs.get(repo.top) ?? 0) > Date.now()) return null;
    try {
      const result = await readLog(repo, logRange(repo, input, true), GIT_REFS_TIMEOUT_MS);
      return result.code === 0 ? result : null;
    } catch (error) {
      if (!(error instanceof GitTimedOut)) throw error;
      slowRefs.set(repo.top, Date.now() + SLOW_REFS_PAUSE_MS);
      return null;
    }
  }

  /** `git fetch --all --prune` with no prompts. It only moves remote-tracking refs; it never merges. */
  async function fetchRemotes(repo: Repository): Promise<string | undefined> {
    try {
      const result = await run(repo.top, ["fetch", "--all", "--prune", "--quiet"]);
      if (result.code === 0) return undefined;
      return gitText(failure(result).message);
    } catch (error) {
      return gitText(error instanceof Error ? error.message : "Git could not fetch from the remote.");
    }
  }

  async function log(input: ExplorerGitLogInput): Promise<ExplorerGitLog> {
    return guarded<ExplorerGitLog>(
      async () => {
        const repo = await repository(input);
        const fetchError = input.fetch === true ? await fetchRemotes(repo) : undefined;
        const fetched = fetchError === undefined ? {} : { fetchError };
        const wide = await allBranchesLog(repo, input);
        const allBranches = wide !== null;
        const range = logRange(repo, input, allBranches);
        const [result, refs] = await Promise.all([wide ?? readLog(repo, range), commitRefs(repo, range)]);
        if (result.code !== 0) {
          if (/does not have any commits yet|bad default revision|unknown revision/iu.test(result.stderr))
            return { state: "ready", commits: [], more: false, allBranches, ...fetched };
          throw failure(result);
        }
        const commits = parseGitLog(result.stdout.toString("utf8")).map((commit) => ({
          ...commit,
          refs: refs.get(commit.hash) ?? [],
        }));
        return {
          state: "ready",
          commits: commits.slice(0, input.limit),
          more: commits.length > input.limit,
          allBranches,
          ...fetched,
        };
      },
      (state) => ({ state, commits: [], more: false }),
    );
  }

  async function commitFiles(input: ExplorerGitCommitInput): Promise<ExplorerGitCommitFiles> {
    return guarded<ExplorerGitCommitFiles>(
      async () => {
        const repo = await repository(input);
        const first = (await parents(repo, input.hash))[0];
        const compared = first === undefined ? ["--root", input.hash] : [first, input.hash];
        const text = await output(repo.folder, [
          "diff-tree",
          "--no-commit-id",
          "--name-status",
          "-r",
          "-M",
          "-z",
          ...compared,
          "--",
          ".",
        ]);
        const files = parseGitNameStatus(text, repo.top).filter((file) => isPathInside(repo.folder, file.path));
        return {
          state: "ready",
          files: files.slice(0, EXPLORER_LIMITS.gitCommitFiles),
          truncated: files.length > EXPLORER_LIMITS.gitCommitFiles,
        };
      },
      (state) => ({ state, files: [], truncated: false }),
    );
  }

  async function diff(input: ExplorerGitDiffInput): Promise<ExplorerGitDiff> {
    return guarded<ExplorerGitDiff>(
      async () => {
        const repo = await repository(input);
        const allowed = await roots(input.scope);
        const path = await resolveNearest(allowed, input.path);
        const original = input.originalPath === null ? path : await resolveNearest(allowed, input.originalPath);
        if (!isPathInside(repo.top, path) || !isPathInside(repo.top, original)) {
          throw new ExplorerRefused("outside", sourceText("error.explorer.outside"));
        }
        const first = input.hash === null ? undefined : (await parents(repo, input.hash))[0];
        const [before, after] = await Promise.all([
          input.hash === null
            ? blob(repo, "HEAD", original)
            : first === undefined
              ? Promise.resolve(null)
              : blob(repo, first, original),
          input.hash === null ? workingFile(path) : blob(repo, input.hash, path),
        ]);
        const tooLarge = before === "too-large" || after === "too-large";
        const texts = [before, after].map((side) => {
          if (side === null || side === "too-large") return null;
          return isBinary(side) ? BINARY : (decodeText(side)?.content ?? BINARY);
        });
        const binary = texts.includes(BINARY);
        const shown = (text: string | symbol | null | undefined) =>
          binary || tooLarge || typeof text !== "string" ? null : text;
        return {
          state: "ready",
          path: input.path,
          original: shown(texts[0]),
          modified: shown(texts[1]),
          binary,
          tooLarge,
        };
      },
      (state) => ({ state, path: input.path, original: null, modified: null, binary: false, tooLarge: false }),
    );
  }

  const actions = createExplorerGitActions({
    run,
    repository: (input) => repository(input, true),
    unavailable: (error) => (error instanceof GitUnavailable ? error.state : null),
    ...(searchPath ? { searchPath } : {}),
  });

  return { status, log, commitFiles, diff, actionPlan: actions.plan, actionRun: actions.run };
}
