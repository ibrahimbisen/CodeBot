import { execFile } from "node:child_process";
import { stat } from "node:fs/promises";
import { isAbsolute, join, relative, resolve, sep } from "node:path";
import {
  EXPLORER_GIT_HOOKS,
  type ExplorerGhState,
  type ExplorerGitActionInput,
  type ExplorerGitActionPlan,
  type ExplorerGitActionResult,
  type ExplorerGitActionRunInput,
  type ExplorerGitHook,
  type ExplorerGitPullRequestInput,
} from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { isPathInside } from "../../backend/path-containment";

const HOOK_TIMEOUT_MS = 10 * 60_000;
const PROBE_TIMEOUT_MS = 8_000;
const GH_PROBE_TIMEOUT_MS = 8_000;
const GH_CREATE_TIMEOUT_MS = 90_000;
const DIFF_CHARS = 24_000;
const TEXT_CHARS = 2_000;
const PULL_REQUEST_URL = /https:\/\/\S+\/pull\/\d+/u;
const GITHUB_REMOTE =
  /^(?:https:\/\/(?:[^@/]+@)?|ssh:\/\/git@|git@)github\.com[:/]([^/\s]+)\/([^/\s]+?)(?:\.git)?\/?$/u;

export interface GitActionResult {
  stdout: Buffer;
  stderr: string;
  code: number;
}

export interface GitActionRepository {
  folder: string;
  top: string;
}

export interface ExplorerGitActionDependencies {
  run: (
    cwd: string,
    args: readonly string[],
    options?: { timeout?: number; limit?: number },
  ) => Promise<GitActionResult>;
  repository: (input: ExplorerGitActionInput) => Promise<GitActionRepository>;
  unavailable: (error: unknown) => ExplorerGitActionPlan["state"] | null;
  searchPath?: () => Promise<string | null>;
}

interface Spec {
  cwd: string;
  specs: string[];
}

interface ProgramResult {
  code: number | null;
  stdout: string;
  stderr: string;
}

function clipped(text: string, limit: number): string {
  return text.length > limit ? `${text.slice(0, limit - 1)}…` : text;
}

function firstLine(text: string): string {
  const line =
    text
      .split(/\r?\n/u)
      .map((part) => part.trim())
      .find((part) => part !== "") ?? "";
  return clipped(line.replace(/^(?:fatal|error): /u, ""), TEXT_CHARS);
}

function gitFailed(result: GitActionResult): Error {
  const detail = firstLine(result.stderr.trim() === "" ? result.stdout.toString("utf8") : result.stderr);
  return new Error(sourceText("error.explorer.gitFailed", { detail }));
}

export function githubWebUrl(remoteUrl: string): string | null {
  const match = GITHUB_REMOTE.exec(remoteUrl.trim());
  return match ? `https://github.com/${match[1]}/${match[2]}` : null;
}

function compareUrl(web: string, base: string, head: string): string {
  return `${web}/compare/${base}...${head}?expand=1`;
}

function literal(top: string, path: string): string {
  const target = resolve(path);
  if (!isAbsolute(path) || !isPathInside(top, target)) throw new Error(sourceText("error.explorer.outside"));
  const inside = relative(top, target);
  if (inside === "" || inside.split(sep).includes("..")) throw new Error(sourceText("error.explorer.outside"));
  return `:(literal)${inside.split(sep).join("/")}`;
}

function specOf(repo: GitActionRepository, paths: readonly string[] | null): Spec {
  if (paths === null) return { cwd: repo.folder, specs: ["."] };
  const specs = new Set<string>();
  for (const path of paths) {
    if (!isPathInside(repo.folder, resolve(path))) throw new Error(sourceText("error.explorer.outside"));
    specs.add(literal(repo.top, path));
  }
  return { cwd: repo.top, specs: [...specs] };
}

async function isRunnable(path: string): Promise<boolean> {
  try {
    const stats = await stat(path);
    return stats.isFile() && (process.platform === "win32" || (stats.mode & 0o111) !== 0);
  } catch {
    return false;
  }
}

export function createExplorerGitActions({ run, repository, unavailable, searchPath }: ExplorerGitActionDependencies) {
  async function line(cwd: string, args: readonly string[]): Promise<string | null> {
    const result = await run(cwd, args, { timeout: PROBE_TIMEOUT_MS });
    const text = result.stdout.toString("utf8").trim();
    return result.code === 0 && text !== "" ? text : null;
  }

  async function long(cwd: string, args: readonly string[]): Promise<string> {
    const result = await run(cwd, args, { limit: HOOK_TIMEOUT_MS });
    if (result.code !== 0) throw gitFailed(result);
    return result.stdout.toString("utf8");
  }

  async function program(cwd: string, args: readonly string[], timeout: number): Promise<ProgramResult | null> {
    const path = (await searchPath?.()) ?? null;
    return new Promise((done) => {
      execFile(
        "gh",
        args,
        {
          cwd,
          timeout,
          windowsHide: true,
          maxBuffer: 4 * 1_024 * 1_024,
          env: {
            ...process.env,
            ...(path === null ? {} : { PATH: path }),
            GH_PROMPT_DISABLED: "1",
            GH_NO_UPDATE_NOTIFIER: "1",
            NO_COLOR: "1",
            GIT_TERMINAL_PROMPT: "0",
          },
        },
        (error, stdout, stderr) => {
          if (error && typeof error.code !== "number") {
            done(null);
            return;
          }
          done({ code: error ? Number(error.code) : 0, stdout: String(stdout), stderr: String(stderr) });
        },
      );
    });
  }

  async function ghState(cwd: string): Promise<ExplorerGhState> {
    const result = await program(cwd, ["auth", "status", "--hostname", "github.com"], GH_PROBE_TIMEOUT_MS);
    if (result === null) return "missing";
    return result.code === 0 ? "ready" : "signed-out";
  }

  function currentBranch(repo: GitActionRepository): Promise<string | null> {
    return line(repo.top, ["symbolic-ref", "--short", "-q", "HEAD"]);
  }

  async function pushRemote(repo: GitActionRepository, branch: string | null): Promise<string | null> {
    if (branch !== null)
      for (const key of [`branch.${branch}.pushRemote`, `branch.${branch}.remote`]) {
        const remote = await line(repo.top, ["config", "--get", key]);
        if (remote !== null) return remote;
      }
    const pushDefault = await line(repo.top, ["config", "--get", "remote.pushDefault"]);
    if (pushDefault !== null) return pushDefault;
    const remotes = ((await line(repo.top, ["remote"])) ?? "")
      .split(/\r?\n/u)
      .map((name) => name.trim())
      .filter(Boolean);
    return remotes.find((name) => name === "origin") ?? remotes[0] ?? null;
  }

  async function defaultBranch(repo: GitActionRepository, remote: string | null): Promise<string | null> {
    if (remote !== null) {
      const name = await line(repo.top, ["symbolic-ref", "--short", "-q", `refs/remotes/${remote}/HEAD`]);
      if (name !== null) return name.startsWith(`${remote}/`) ? name.slice(remote.length + 1) : name;
    }
    for (const candidate of ["main", "master", "trunk"])
      if ((await line(repo.top, ["rev-parse", "--verify", "-q", `refs/heads/${candidate}`])) !== null) return candidate;
    return null;
  }

  function upstream(repo: GitActionRepository): Promise<string | null> {
    return line(repo.top, ["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]);
  }

  async function webUrl(repo: GitActionRepository, remote: string | null): Promise<string | null> {
    if (remote === null) return null;
    const url = await line(repo.top, ["remote", "get-url", remote]);
    return url === null ? null : githubWebUrl(url);
  }

  async function hooks(repo: GitActionRepository): Promise<ExplorerGitHook[]> {
    const custom = await line(repo.top, ["config", "--get", "core.hooksPath"]);
    const folder = custom ?? (await line(repo.top, ["rev-parse", "--git-path", "hooks"]));
    if (folder === null) return [];
    const absolute = isAbsolute(folder) ? folder : join(repo.top, folder);
    const found: ExplorerGitHook[] = [];
    for (const hook of EXPLORER_GIT_HOOKS) if (await isRunnable(join(absolute, hook))) found.push(hook);
    return found;
  }

  async function diffText(repo: GitActionRepository, spec: Spec): Promise<string> {
    const names = await run(spec.cwd, ["status", "--porcelain=v1", "--untracked-files=all", "--", ...spec.specs]);
    let text = names.stdout.toString("utf8");
    if ((await line(repo.top, ["rev-parse", "--verify", "-q", "HEAD"])) !== null) {
      const diff = await run(spec.cwd, [
        "diff",
        "HEAD",
        "--no-color",
        "--no-ext-diff",
        "--stat",
        "--patch",
        "--",
        ...spec.specs,
      ]).catch(() => null);
      if (diff) text += `\n${diff.stdout.toString("utf8")}`;
    }
    return text.length > DIFF_CHARS ? `${text.slice(0, DIFF_CHARS)}\n[diff cut]\n` : text;
  }

  async function plan(input: ExplorerGitActionInput): Promise<ExplorerGitActionPlan> {
    try {
      const repo = await repository(input);
      const spec = specOf(repo, input.paths);
      const branch = await currentBranch(repo);
      const remote = await pushRemote(repo, branch);
      const web = await webUrl(repo, remote);
      return {
        state: "ready",
        repository: repo.top,
        branch,
        defaultBranch: await defaultBranch(repo, remote),
        upstream: await upstream(repo),
        remote,
        webUrl: web,
        hooks: await hooks(repo),
        gh: web === null ? "missing" : await ghState(repo.top),
        diff: await diffText(repo, spec),
      };
    } catch (error) {
      const state = unavailable(error);
      if (state === null) throw error;
      return {
        state,
        repository: null,
        branch: null,
        defaultBranch: null,
        upstream: null,
        remote: null,
        webUrl: null,
        hooks: [],
        gh: "missing",
        diff: "",
      };
    }
  }

  async function newBranch(repo: GitActionRepository, name: string): Promise<void> {
    const check = await run(repo.top, ["check-ref-format", "--branch", name], { timeout: PROBE_TIMEOUT_MS });
    if (check.code !== 0) throw gitFailed(check);
    await long(repo.top, ["switch", "-c", name]);
  }

  async function push(repo: GitActionRepository, branch: string): Promise<boolean> {
    if ((await upstream(repo)) !== null) {
      const remote = await line(repo.top, ["config", "--get", `branch.${branch}.remote`]);
      const merge = await line(repo.top, ["config", "--get", `branch.${branch}.merge`]);
      if (remote !== null && merge !== null) {
        await long(repo.top, ["push", remote, `HEAD:${merge}`]);
        return false;
      }
    }
    const remote = await pushRemote(repo, branch);
    if (remote === null) throw new Error(sourceText("error.explorer.gitNoRemote"));
    await long(repo.top, ["push", "-u", remote, branch]);
    return true;
  }

  async function pullRequest(
    repo: GitActionRepository,
    input: ExplorerGitPullRequestInput,
    base: string,
    head: string,
  ): Promise<{ url: string } | { error: string }> {
    const result = await program(
      repo.top,
      ["pr", "create", "--title", input.title, "--body", input.body, "--base", base, "--head", head],
      GH_CREATE_TIMEOUT_MS,
    );
    if (result === null) return { error: sourceText("error.explorer.ghNoAnswer") };
    const found = PULL_REQUEST_URL.exec(`${result.stdout}\n${result.stderr}`);
    if (found) return { url: found[0] };
    return { error: firstLine(result.stderr.trim() === "" ? result.stdout : result.stderr) };
  }

  async function runAction(input: ExplorerGitActionRunInput): Promise<ExplorerGitActionResult> {
    const repo = await repository(input).catch((error: unknown) => {
      const state = unavailable(error);
      if (state === "git-missing") throw new Error(sourceText("error.explorer.gitMissing"));
      if (state !== null) throw new Error(sourceText("error.explorer.notRepository"));
      throw error;
    });
    const spec = specOf(repo, input.paths);
    if (input.branch !== null) await newBranch(repo, input.branch.trim());
    const branch = await currentBranch(repo);
    const base = await defaultBranch(repo, await pushRemote(repo, branch));
    if (input.push) {
      if (branch === null) throw new Error(sourceText("error.explorer.gitDetached"));
      if (branch === base && !input.pushToDefault) throw new Error(sourceText("error.explorer.gitDefaultBranch"));
    }
    await long(spec.cwd, ["add", "-A", "--", ...spec.specs]);
    await long(spec.cwd, ["commit", "--only", "-m", input.message, "--", ...spec.specs]);
    const result: ExplorerGitActionResult = {
      commit: (await line(repo.top, ["rev-parse", "HEAD"])) ?? "",
      branch,
      pushed: false,
      upstreamSet: false,
      pullRequestUrl: null,
      compareUrl: null,
      pullRequestError: null,
    };
    if (!input.push || branch === null) return result;
    result.upstreamSet = await push(repo, branch);
    result.pushed = true;
    if (input.pullRequest === null) return result;
    const web = await webUrl(repo, await pushRemote(repo, branch));
    if (web === null || base === null) {
      result.pullRequestError = sourceText("error.explorer.gitNotGithub");
      return result;
    }
    result.compareUrl = compareUrl(web, base, branch);
    if ((await ghState(repo.top)) === "ready") {
      const made = await pullRequest(repo, input.pullRequest, base, branch);
      if ("url" in made) result.pullRequestUrl = made.url;
      else result.pullRequestError = made.error;
    }
    return result;
  }

  return { plan, run: runAction };
}
