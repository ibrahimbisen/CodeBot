import { mkdir, open, readdir, readFile, stat } from "node:fs/promises";
import { dirname, extname, join, posix } from "node:path";
import { PROJECT_FILE_MAP_PATH } from "@codebot/contracts/ipc";
import { isDynamicRecord, isString } from "@codebot/contracts/runtime-values";
import { createCodeBotLogger, toLogValue } from "@codebot/logging";
import { Effect } from "effect";
import { writeFileAtomically } from "../atomic-json-file";
import { isMissingFileError } from "../file-errors";

const logger = createCodeBotLogger("project-file-map");

const FILE_MAP_REFRESH_MS = 10 * 60 * 1_000;
const MAP_CHARACTERS = 16_000;
const SCAN_ENTRIES = 20_000;
const SCAN_DEPTH = 12;
const FILES_PER_FOLDER = 12;
const HEAD_BYTES = 4_096;
const DESCRIPTION_CHARACTERS = 110;
const DESCRIBED_FILES = 600;
const MAP_TITLE = "# File map";
const MAP_OWNER_LINE = "CodeBot writes this file. Do not edit it: the app replaces it when files change.";

const SKIPPED_FOLDERS = new Set([
  ".git",
  ".hg",
  ".svn",
  "node_modules",
  "dist",
  "build",
  "out",
  ".next",
  ".nuxt",
  ".turbo",
  ".cache",
  ".parcel-cache",
  ".codebot-build",
  "coverage",
  "target",
  "__pycache__",
  ".venv",
  "venv",
  ".tox",
  "Pods",
  "DerivedData",
  ".gradle",
  ".idea",
]);

const SKIPPED_FILES = new Set([".DS_Store", "Thumbs.db"]);

const IMPORTANT_FILES = [
  "README.md",
  "CLAUDE.md",
  "AGENTS.md",
  "package.json",
  "Cargo.toml",
  "go.mod",
  "pyproject.toml",
  "index.ts",
  "index.tsx",
  "index.js",
  "main.ts",
  "main.py",
  "main.go",
  "lib.rs",
  "main.rs",
  "mod.rs",
  "__init__.py",
  "app.ts",
  "app.tsx",
];

const CODE_EXTENSIONS = new Set([
  ".ts",
  ".tsx",
  ".js",
  ".jsx",
  ".mjs",
  ".cjs",
  ".py",
  ".rs",
  ".go",
  ".rb",
  ".java",
  ".kt",
  ".swift",
  ".c",
  ".h",
  ".cc",
  ".cpp",
  ".hpp",
  ".cs",
  ".php",
  ".sh",
]);

interface IgnoreRule {
  base: string;
  pattern: RegExp;
  negated: boolean;
  folderOnly: boolean;
}

interface MapFolder {
  name: string;
  path: string;
  folders: MapFolder[];
  files: string[];
  total: number;
  summarized: boolean;
}

interface ScanState {
  entries: number;
  stopped: boolean;
}

function globSource(glob: string): string {
  let source = "";
  for (let index = 0; index < glob.length; index += 1) {
    const character = glob[index] ?? "";
    if (character === "*") {
      if (glob[index + 1] === "*") {
        const slash = glob[index + 2] === "/";
        source += slash ? "(?:.*/)?" : ".*";
        index += slash ? 2 : 1;
      } else source += "[^/]*";
    } else if (character === "?") source += "[^/]";
    else if (character === "[") {
      const end = glob.indexOf("]", index + 1);
      if (end === -1) source += "\\[";
      else {
        source += `[${glob
          .slice(index + 1, end)
          .replace(/^!/, "^")
          .replace(/\\/g, "\\\\")}]`;
        index = end;
      }
    } else source += character.replace(/[.+^${}()|\\]/g, "\\$&");
  }
  return source;
}

function ignoreRule(line: string, base: string): IgnoreRule | null {
  let text = line.replace(/(?<!\\)\s+$/, "");
  if (!text || text.startsWith("#")) return null;
  const negated = text.startsWith("!");
  if (negated) text = text.slice(1);
  const folderOnly = text.endsWith("/");
  if (folderOnly) text = text.replace(/\/+$/, "");
  const anchored = text.includes("/");
  text = text.replace(/^\//, "").replace(/\\(.)/g, "$1");
  if (!text) return null;
  const body = globSource(text);
  return {
    base,
    pattern: new RegExp(anchored ? `^${body}$` : `(?:^|/)${body}$`),
    negated,
    folderOnly,
  };
}

async function readIgnoreRules(folder: string, base: string): Promise<IgnoreRule[]> {
  const text = await readFile(join(folder, ".gitignore"), "utf8").catch(() => "");
  return text
    .split(/\r?\n/)
    .map((line) => ignoreRule(line, base))
    .filter((rule): rule is IgnoreRule => rule !== null);
}

function ignored(rules: readonly IgnoreRule[], path: string, folder: boolean): boolean {
  let result = false;
  for (const rule of rules) {
    if (rule.folderOnly && !folder) continue;
    if (rule.base && !path.startsWith(`${rule.base}/`)) continue;
    const local = rule.base ? path.slice(rule.base.length + 1) : path;
    if (rule.pattern.test(local)) result = !rule.negated;
  }
  return result;
}

async function scanFolder(
  root: string,
  path: string,
  name: string,
  depth: number,
  inherited: readonly IgnoreRule[],
  state: ScanState,
): Promise<MapFolder> {
  const node: MapFolder = { name, path, folders: [], files: [], total: 0, summarized: false };
  const absolute = path ? join(root, path) : root;
  const rules = [...inherited, ...(await readIgnoreRules(absolute, path))];
  const entries = await readdir(absolute, { withFileTypes: true }).catch(() => []);
  entries.sort((left, right) => left.name.localeCompare(right.name));
  for (const entry of entries) {
    if (state.entries >= SCAN_ENTRIES) {
      state.stopped = true;
      break;
    }
    state.entries += 1;
    const child = path ? posix.join(path, entry.name) : entry.name;
    if (entry.isDirectory()) {
      if (SKIPPED_FOLDERS.has(entry.name) || ignored(rules, child, true)) continue;
      const hidden = entry.name.startsWith(".");
      const folder =
        depth >= SCAN_DEPTH
          ? { name: entry.name, path: child, folders: [], files: [], total: 0, summarized: true }
          : await scanFolder(root, child, entry.name, depth + 1, rules, state);
      folder.summarized ||= hidden;
      node.folders.push(folder);
      node.total += folder.total;
    } else if (entry.isFile()) {
      if (SKIPPED_FILES.has(entry.name) || ignored(rules, child, false)) continue;
      node.files.push(entry.name);
      node.total += 1;
    }
  }
  return node;
}

function importance(name: string): number {
  const index = IMPORTANT_FILES.indexOf(name);
  return index === -1 ? IMPORTANT_FILES.length : index;
}

function shortText(text: string): string {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > DESCRIPTION_CHARACTERS ? `${flat.slice(0, DESCRIPTION_CHARACTERS - 1)}…` : flat;
}

const NOISE_LINE = /^(?:copyright|spdx|license|eslint|prettier|@ts-|biome-ignore|#!|-\*-|use strict|<reference)/i;

function commentDescription(head: string): string | null {
  const block = head.match(/^\s*\/\*\*?([\s\S]*?)\*\//);
  const lines = block
    ? (block[1] ?? "").split("\n").map((line) => line.replace(/^\s*\*\s?/, ""))
    : head
        .split("\n")
        .slice(0, 12)
        .map((line) => line.trim())
        .filter((line) => line.startsWith("//") || line.startsWith("#") || line.startsWith('"""'))
        .map((line) => line.replace(/^(?:\/\/+|#+|""")\s?/, ""));
  const text = lines
    .map((line) => line.trim())
    .filter((line) => line && !line.startsWith("@") && !NOISE_LINE.test(line))
    .join(" ");
  return text ? shortText(text) : null;
}

function exportedNames(head: string, extension: string): string[] {
  const pattern =
    extension === ".py"
      ? /^(?:async\s+)?(?:def|class)\s+([A-Za-z_]\w*)/gm
      : extension === ".go"
        ? /^func\s+(?:\([^)]*\)\s*)?([A-Z]\w*)/gm
        : extension === ".rs"
          ? /^pub\s+(?:async\s+)?(?:fn|struct|enum|trait|mod)\s+(\w+)/gm
          : /^export\s+(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(?:function\*?|class|const|let|interface|type|enum)\s+([A-Za-z_$][\w$]*)/gm;
  return [...head.matchAll(pattern)].map((match) => match[1] ?? "").filter((name) => !name.startsWith("_"));
}

async function readHead(path: string): Promise<string> {
  const handle = await open(path, "r");
  try {
    const buffer = Buffer.alloc(HEAD_BYTES);
    const { bytesRead } = await handle.read(buffer, 0, HEAD_BYTES, 0);
    return buffer.subarray(0, bytesRead).toString("utf8");
  } finally {
    await handle.close();
  }
}

async function describe(path: string, name: string): Promise<string | null> {
  const extension = extname(name).toLowerCase();
  if (name === "package.json") {
    const parsed = JSON.parse(await readFile(path, "utf8").catch(() => "{}"));
    if (!isDynamicRecord(parsed)) return null;
    const description = isString(parsed.description) ? parsed.description : "";
    const packageName = isString(parsed.name) ? parsed.name : "";
    return shortText([packageName, description].filter(Boolean).join(": ")) || null;
  }
  if (extension === ".md" || extension === ".mdx") {
    const head = await readHead(path);
    const heading = head.match(/^#{1,3}\s+(.+)$/m)?.[1];
    return heading ? shortText(heading) : null;
  }
  if (!CODE_EXTENSIONS.has(extension)) return null;
  const head = await readHead(path);
  const comment = commentDescription(head);
  if (comment) return comment;
  const names = [...new Set(exportedNames(head, extension))];
  if (names.length === 0) return null;
  return shortText(`exports ${names.slice(0, 5).join(", ")}${names.length > 5 ? ", …" : ""}`);
}

class MapWriter {
  readonly #root: string;
  readonly #descriptions = new Map<string, string | null>();

  constructor(root: string) {
    this.#root = root;
  }

  async #description(path: string, name: string): Promise<string | null> {
    if (this.#descriptions.has(path)) return this.#descriptions.get(path) ?? null;
    const text =
      this.#descriptions.size < DESCRIBED_FILES ? await describe(join(this.#root, path), name).catch(() => null) : null;
    this.#descriptions.set(path, text);
    return text;
  }

  async render(tree: MapFolder, depthLimit: number, limit: number): Promise<string[]> {
    const lines: string[] = [];
    let size = 0;
    const add = (line: string): boolean => {
      if (size + line.length + 1 > limit) return false;
      lines.push(line);
      size += line.length + 1;
      return true;
    };
    const walk = async (folder: MapFolder, depth: number): Promise<boolean> => {
      const indent = "  ".repeat(depth);
      for (const child of folder.folders) {
        if (child.total === 0) continue;
        const expand = !child.summarized && depth + 1 < depthLimit;
        if (!add(`${indent}- \`${child.name}/\` (${fileCount(child.total)})`)) return false;
        if (expand && !(await walk(child, depth + 1))) return false;
      }
      const files = [...folder.files].sort(
        (left, right) => importance(left) - importance(right) || left.localeCompare(right),
      );
      for (const name of files.slice(0, FILES_PER_FOLDER)) {
        const path = folder.path ? posix.join(folder.path, name) : name;
        const description = await this.#description(path, name);
        if (!add(`${indent}- \`${name}\`${description ? `: ${description}` : ""}`)) return false;
      }
      if (files.length > FILES_PER_FOLDER && !add(`${indent}- … ${fileCount(files.length - FILES_PER_FOLDER)} more`))
        return false;
      return true;
    };
    const complete = await walk(tree, 0);
    if (!complete) lines.push("- … (the map stops here: size limit)");
    return lines;
  }
}

function fileCount(count: number): string {
  return count === 1 ? "1 file" : `${count} files`;
}

async function buildMap(root: string): Promise<string> {
  const state: ScanState = { entries: 0, stopped: false };
  const tree = await scanFolder(root, "", "", 0, [], state);
  const header = [
    MAP_TITLE,
    "",
    MAP_OWNER_LINE,
    "Each folder shows its file count. Each file shows its first heading, doc comment or exports.",
    "Folders that start with a dot, and very deep folders, show only their file count.",
    ...(state.stopped ? [`The scan stopped after ${SCAN_ENTRIES} entries, so some folders are missing.`] : []),
    "",
  ];
  const budget = MAP_CHARACTERS - header.join("\n").length;
  const writer = new MapWriter(root);
  let body: string[] = [];
  for (let depthLimit = 6; depthLimit >= 1; depthLimit -= 1) {
    body = await writer.render(tree, depthLimit, budget);
    if (body.at(-1)?.startsWith("- … (the map stops here") !== true) break;
  }
  return `${[...header, ...body].join("\n")}\n`;
}

const lastRefresh = new Map<string, number>();
const refreshing = new Map<string, Promise<void>>();

function writtenByApp(text: string): boolean {
  return text.startsWith(`${MAP_TITLE}\n\n${MAP_OWNER_LINE}\n`);
}

async function readMapHead(path: string): Promise<string | null> {
  return readHead(path).catch((error: unknown) => {
    if (isMissingFileError(error)) return null;
    throw error;
  });
}

async function rewriteMap(root: string): Promise<void> {
  const path = join(root, PROJECT_FILE_MAP_PATH);
  const text = await buildMap(root);
  const current = await readFile(path, "utf8").catch((error: unknown) => {
    if (isMissingFileError(error)) return null;
    throw error;
  });
  if (current === text) return;
  if (current !== null && !writtenByApp(current)) return;
  await mkdir(dirname(path), { recursive: true });
  await Effect.runPromise(writeFileAtomically(path, text));
  logger.info("Wrote the file map.", { characters: text.length });
}

function startRefresh(root: string): Promise<void> {
  const running = refreshing.get(root);
  if (running) return running;
  lastRefresh.set(root, Date.now());
  const next = rewriteMap(root)
    .catch((error: unknown) => logger.warn("Could not write the file map.", { folder: root, error: toLogValue(error) }))
    .finally(() => refreshing.delete(root));
  refreshing.set(root, next);
  return next;
}

export const refreshFileMap = Effect.fn("ProjectFileMap.refresh")(function* (root: string) {
  const path = join(root, PROJECT_FILE_MAP_PATH);
  const written = yield* Effect.promise(() => stat(path).catch(() => null));
  if (!written) {
    yield* Effect.promise(() => startRefresh(root));
    return yield* Effect.promise(async () => {
      const head = await readMapHead(path).catch(() => null);
      return head !== null && writtenByApp(head);
    });
  }
  const head = yield* Effect.promise(() => readMapHead(path).catch(() => null));
  if (head === null || !writtenByApp(head)) return false;
  const last = Math.max(lastRefresh.get(root) ?? 0, written.mtimeMs);
  if (Date.now() - last >= FILE_MAP_REFRESH_MS) void startRefresh(root);
  return true;
});
