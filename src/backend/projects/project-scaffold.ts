import { constants } from "node:fs";
import { copyFile, lstat, mkdir, readdir, readFile, realpath, stat } from "node:fs/promises";
import { homedir } from "node:os";
import { isAbsolute, join, parse } from "node:path";
import { DEFAULT_PROJECT_SCAFFOLD, PROJECT_FILE_MAP_PATH, type ProjectScaffoldSetting } from "@codebot/contracts/ipc";
import { sourceText } from "@codebot/i18n/source";
import { createCodeBotLogger, toLogValue } from "@codebot/logging";
import { Effect } from "effect";
import { isMissingFileError } from "../file-errors";
import { isPathInside } from "../path-containment";
import { agentProjectContext } from "./project-context";
import { refreshFileMap } from "./project-file-map";

const logger = createCodeBotLogger("project-scaffold");

const TEMPLATE_INSTRUCTIONS_FILE = "CLAUDE.md";
const TEMPLATE_FOLDER = ".claude";
const TEMPLATE_FILE_LIMIT = 5_000;
const TEMPLATE_BYTE_LIMIT = 64 * 1024 * 1024;

type ScaffoldTarget = "project" | "agent-folder";

interface ScaffoldSource {
  settings: () => ProjectScaffoldSetting;
  bundledTemplate: string | null;
}

interface CopyCount {
  files: number;
  bytes: number;
  kept: number;
  capped: boolean;
}

let source: ScaffoldSource = { settings: () => DEFAULT_PROJECT_SCAFFOLD, bundledTemplate: null };

export function setProjectScaffoldSource(next: ScaffoldSource): void {
  source = next;
}

const copies = new Map<string, Promise<void>>();

async function entryExists(path: string): Promise<boolean> {
  return lstat(path).then(
    () => true,
    (error: unknown) => {
      if (isMissingFileError(error)) return false;
      throw error;
    },
  );
}

async function isFolder(path: string): Promise<boolean> {
  return (await stat(path).catch(() => null))?.isDirectory() === true;
}

async function isRealFolder(path: string): Promise<boolean> {
  return (await lstat(path).catch(() => null))?.isDirectory() === true;
}

function isExistingEntryError(error: unknown): boolean {
  return error instanceof Error && "code" in error && error.code === "EEXIST";
}

async function usableTemplateFolder(folder: string): Promise<boolean> {
  if (!isAbsolute(folder) || !(await isFolder(folder))) return false;
  const real = await realpath(folder);
  const home = await realpath(homedir()).catch(() => homedir());
  if (parse(real).root === real || isPathInside(real, home)) return false;
  return (
    (await stat(join(real, TEMPLATE_INSTRUCTIONS_FILE)).catch(() => null))?.isFile() === true ||
    (await isRealFolder(join(real, TEMPLATE_FOLDER)))
  );
}

export async function checkTemplateFolder(folder: string): Promise<void> {
  if (folder === "") return;
  if (!(await usableTemplateFolder(folder).catch(() => false)))
    throw new Error(sourceText("error.team.projectTemplateFolderInvalid"));
}

async function copyNewFile(from: string, to: string, copied: CopyCount): Promise<void> {
  const size = (await lstat(from)).size;
  if (copied.bytes + size > TEMPLATE_BYTE_LIMIT) {
    copied.capped = true;
    return;
  }
  try {
    await copyFile(from, to, constants.COPYFILE_EXCL);
    copied.files += 1;
    copied.bytes += size;
  } catch (error) {
    if (!isExistingEntryError(error)) throw error;
    copied.kept += 1;
  }
}

async function copyTree(from: string, to: string, copied: CopyCount): Promise<void> {
  if ((await entryExists(to)) && !(await isRealFolder(to))) {
    copied.kept += 1;
    return;
  }
  await mkdir(to, { recursive: true });
  for (const entry of await readdir(from, { withFileTypes: true })) {
    if (copied.files >= TEMPLATE_FILE_LIMIT || copied.capped) {
      copied.capped = true;
      return;
    }
    const source = join(from, entry.name);
    const target = join(to, entry.name);
    if (entry.isDirectory()) await copyTree(source, target, copied);
    else if (entry.isFile()) await copyNewFile(source, target, copied);
  }
}

async function templateFolder(settings: ProjectScaffoldSetting): Promise<string | null> {
  if (!settings.templateFolder)
    return source.bundledTemplate && (await isFolder(source.bundledTemplate)) ? source.bundledTemplate : null;
  return (await usableTemplateFolder(settings.templateFolder).catch(() => false)) ? settings.templateFolder : null;
}

async function copyTemplate(folder: string, target: ScaffoldTarget): Promise<void> {
  const settings = source.settings();
  if (!settings.templateCopy) return;
  const template = await templateFolder(settings);
  if (!template) {
    logger.info("Skipped the project template: the template folder is missing or not usable.", {
      template: settings.templateFolder ? "custom" : "bundled",
    });
    return;
  }
  if (!(await isRealFolder(folder))) return;
  if (
    (await entryExists(join(folder, TEMPLATE_INSTRUCTIONS_FILE))) ||
    (await entryExists(join(folder, TEMPLATE_FOLDER)))
  )
    return;
  const copied: CopyCount = { files: 0, bytes: 0, kept: 0, capped: false };
  const entries: string[] = [];
  if (target === "project" && (await lstat(join(template, TEMPLATE_INSTRUCTIONS_FILE)).catch(() => null))?.isFile()) {
    await copyNewFile(join(template, TEMPLATE_INSTRUCTIONS_FILE), join(folder, TEMPLATE_INSTRUCTIONS_FILE), copied);
    entries.push(TEMPLATE_INSTRUCTIONS_FILE);
  }
  if (await isRealFolder(join(template, TEMPLATE_FOLDER))) {
    await copyTree(join(template, TEMPLATE_FOLDER), join(folder, TEMPLATE_FOLDER), copied);
    entries.push(`${TEMPLATE_FOLDER}/`);
  }
  logger.info("Copied the project template.", {
    template: settings.templateFolder ? "custom" : "bundled",
    target,
    entries,
    files: copied.files,
    kept: copied.kept,
    capped: copied.capped,
  });
}

export const copyProjectTemplate = Effect.fn("ProjectScaffold.copyTemplate")(function* (
  folder: string,
  target: ScaffoldTarget,
) {
  let running = copies.get(folder);
  if (!running) {
    running = copyTemplate(folder, target).finally(() => copies.delete(folder));
    copies.set(folder, running);
  }
  const pending = running;
  yield* Effect.tryPromise(() => pending).pipe(
    Effect.catch((error) =>
      Effect.sync(() =>
        logger.warn("Could not copy the project template.", { folder, error: toLogValue(error.cause) }),
      ),
    ),
  );
});

const CODE_PROJECT_MARKERS = [
  ".git",
  "package.json",
  "Cargo.toml",
  "go.mod",
  "pyproject.toml",
  "requirements.txt",
  "Gemfile",
  "pom.xml",
  "build.gradle",
  "build.gradle.kts",
  "composer.json",
  "CMakeLists.txt",
  "Makefile",
  "deno.json",
  "Package.swift",
  "mix.exs",
];

async function isCodeProject(folder: string): Promise<boolean> {
  for (const marker of CODE_PROJECT_MARKERS)
    if (await entryExists(join(folder, marker)).catch(() => false)) return true;
  return false;
}

export const prepareFileMap = Effect.fn("ProjectScaffold.prepareFileMap")(function* (
  folder: string,
  target: ScaffoldTarget,
) {
  if (!source.settings().fileMap) return false;
  const eligible = yield* Effect.promise(async () => target === "project" || (await isCodeProject(folder)));
  if (!eligible) return false;
  return yield* refreshFileMap(folder);
});

export const fileMapMentioned = Effect.fn("ProjectScaffold.fileMapMentioned")(function* (folder: string) {
  const text = yield* Effect.tryPromise(() => readFile(join(folder, TEMPLATE_INSTRUCTIONS_FILE), "utf8")).pipe(
    Effect.orElseSucceed(() => ""),
  );
  return text.includes("file-map.md");
});

export function agentScaffoldFolder(agent: { id: string; workspacePath: string }): {
  folder: string;
  target: ScaffoldTarget;
} {
  const project = agentProjectContext(agent.id);
  return project
    ? { folder: project.mainFolder, target: "project" }
    : { folder: agent.workspacePath, target: "agent-folder" };
}

export const refreshAgentFileMap = Effect.fn("ProjectScaffold.refreshAgentFileMap")(function* (agent: {
  id: string;
  workspacePath: string;
}) {
  const { folder, target } = agentScaffoldFolder(agent);
  yield* prepareFileMap(folder, target);
});

export function fileMapNote(folder: string): string {
  return `A short file map of this folder is in ${join(folder, PROJECT_FILE_MAP_PATH)}. Read it first to find files. CodeBot rewrites it when files change, so do not edit it; it can be up to 10 minutes old.`;
}
