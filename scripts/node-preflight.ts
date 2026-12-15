import { execFileSync } from "node:child_process";
import { accessSync, constants, existsSync, readdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { delimiter, join } from "node:path";

/**
 * The Node.js check of the development commands. `package.json` asks for Node 24 (`engines.node`) and Wrangler for
 * Node 22, but they run under the first `node` on PATH, which can be an older system Node. When it is too old, the
 * check looks for a newer Node of a version manager (nvm, fnm, Volta, asdf, mise, Homebrew `node@N`) and puts it first
 * on PATH of this process and its children; it never changes the system Node. When there is none, it stops with an
 * error that says what to install.
 */

export interface NodeInstall {
  bin: string;
  version: string;
}

export interface NodePreflightInput {
  projectRoot: string;
  environment?: NodeJS.ProcessEnv;
  home?: string;
  platform?: NodeJS.Platform;
  /** The version of the `node` in `bin`, or null when it does not run. */
  probe?: (bin: string) => string | null;
}

export function requiredNodeMajor(projectRoot: string): number {
  try {
    const manifest = JSON.parse(readFileSync(join(projectRoot, "package.json"), "utf8"));
    const range = manifest?.engines?.node;
    const major = typeof range === "string" ? /(\d+)/u.exec(range)?.[1] : undefined;
    if (major !== undefined) return Number(major);
  } catch {
    // The default below.
  }
  return 24;
}

export function nodeMajor(version: string | null): number | null {
  const major = version === null ? undefined : /^v?(\d+)\./u.exec(version.trim())?.[1];
  return major === undefined ? null : Number(major);
}

function executableName(platform: NodeJS.Platform): "node" | "node.exe" {
  return platform === "win32" ? "node.exe" : "node";
}

/** The folder of the first `node` on PATH. */
export function nodeOnPath(
  environment: NodeJS.ProcessEnv,
  platform: NodeJS.Platform = process.platform,
): string | null {
  const name = executableName(platform);
  for (const folder of (environment.PATH ?? environment.Path ?? "").split(delimiter)) {
    if (folder === "") continue;
    try {
      accessSync(join(folder, name), constants.X_OK);
      return folder;
    } catch {
      // Not in this folder.
    }
  }
  return null;
}

function probeNode(bin: string): string | null {
  try {
    return execFileSync(join(bin, executableName(process.platform)), ["--version"], {
      encoding: "utf8",
      timeout: 10_000,
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
  } catch {
    return null;
  }
}

function folders(path: string): string[] {
  try {
    return readdirSync(path, { withFileTypes: true })
      .filter((entry) => entry.isDirectory())
      .map((entry) => entry.name);
  } catch {
    return [];
  }
}

/** The `bin` folders of the Node versions that version managers installed. */
export function managedNodeFolders(
  environment: NodeJS.ProcessEnv,
  home: string,
  platform: NodeJS.Platform = process.platform,
): string[] {
  const found: string[] = [];
  const binsIn = (root: string, inner: string[]) => {
    for (const name of folders(root)) found.push(join(root, name, ...inner));
  };
  const nvm = environment.NVM_DIR ?? join(home, ".nvm");
  binsIn(join(nvm, "versions", "node"), platform === "win32" ? [] : ["bin"]);
  const fnmRoots = [
    environment.FNM_DIR,
    join(home, ".local", "share", "fnm"),
    join(home, "Library", "Application Support", "fnm"),
    join(home, ".fnm"),
  ];
  for (const root of fnmRoots) {
    if (root) binsIn(join(root, "node-versions"), ["installation", "bin"]);
  }
  binsIn(join(environment.VOLTA_HOME ?? join(home, ".volta"), "tools", "image", "node"), ["bin"]);
  binsIn(join(environment.ASDF_DATA_DIR ?? join(home, ".asdf"), "installs", "nodejs"), ["bin"]);
  binsIn(join(home, ".local", "share", "mise", "installs", "node"), ["bin"]);
  for (const brew of ["/opt/homebrew/opt", "/usr/local/opt"]) {
    for (const name of folders(brew)) if (/^node@\d+$/u.test(name)) found.push(join(brew, name, "bin"));
  }
  return found.filter((bin) => existsSync(join(bin, executableName(platform))));
}

function compareVersions(left: string, right: string): number {
  const parts = (value: string) =>
    value
      .replace(/^v/u, "")
      .split(".")
      .map((part) => Number.parseInt(part, 10) || 0);
  const [a, b] = [parts(left), parts(right)];
  for (let index = 0; index < Math.max(a.length, b.length); index += 1) {
    const difference = (a[index] ?? 0) - (b[index] ?? 0);
    if (difference !== 0) return difference;
  }
  return 0;
}

/** The newest managed Node with at least `major`, or null. */
export function newestManagedNode(
  bins: readonly string[],
  major: number,
  probe: (bin: string) => string | null,
): NodeInstall | null {
  let best: NodeInstall | null = null;
  for (const bin of bins) {
    const version = probe(bin);
    const found = nodeMajor(version);
    if (version === null || found === null || found < major) continue;
    if (best === null || compareVersions(version, best.version) > 0) best = { bin, version };
  }
  return best;
}

export function unsupportedNodeMessage(major: number, found: string | null, bin: string | null): string {
  const current = found === null ? "no `node` on PATH" : `Node ${found} (${bin ?? "PATH"})`;
  return [
    `CodeBot development needs Node.js ${major} or newer (package.json "engines"; Wrangler needs 22 or newer), but it found ${current}.`,
    "No newer Node of nvm, fnm, Volta, asdf, mise or Homebrew node@N was found either.",
    `Install Node ${major} with a version manager and do not change the system Node, for example:`,
    `  nvm install ${major} && nvm use      (the repository's .nvmrc says ${major})`,
    `  fnm install ${major} && fnm use ${major}`,
    `  volta install node@${major}`,
    "Then run the command again.",
  ].join("\n");
}

/**
 * Makes sure the `node` of this process's children is new enough. Returns a note when it put a managed Node first on
 * PATH, null when the Node on PATH is new enough. Throws `unsupportedNodeMessage` when there is no new enough Node.
 */
export function ensureSupportedNode(input: NodePreflightInput): string | null {
  const environment = input.environment ?? process.env;
  const platform = input.platform ?? process.platform;
  const probe = input.probe ?? probeNode;
  const major = requiredNodeMajor(input.projectRoot);
  const bin = nodeOnPath(environment, platform);
  const version = bin === null ? null : probe(bin);
  const found = nodeMajor(version);
  if (found !== null && found >= major) return null;
  const managed = newestManagedNode(managedNodeFolders(environment, input.home ?? homedir(), platform), major, probe);
  if (managed === null) throw new Error(unsupportedNodeMessage(major, version, bin));
  const pathKey = environment.PATH === undefined && environment.Path !== undefined ? "Path" : "PATH";
  environment[pathKey] = [managed.bin, environment[pathKey] ?? ""].filter((part) => part !== "").join(delimiter);
  return (
    `The node on PATH is ${version ?? "missing"}, but CodeBot development needs Node ${major} or newer. ` +
    `This run uses Node ${managed.version} from ${managed.bin}. The system Node does not change.`
  );
}

if (import.meta.main) {
  const projectRoot = join(import.meta.dirname, "..");
  try {
    const note = ensureSupportedNode({ projectRoot });
    process.stdout.write(`${note ?? "The node on PATH is new enough."}\n`);
  } catch (error) {
    process.stderr.write(`${error instanceof Error ? error.message : String(error)}\n`);
    process.exitCode = 1;
  }
}
