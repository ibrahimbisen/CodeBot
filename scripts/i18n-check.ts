import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, relative, resolve, sep } from "node:path";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { type Message, type PluralMessage, TRANSLATED_LOCALES } from "@codebot/i18n";
import { matchingSourceKeys } from "@codebot/i18n/source";
import { createCodeBotLogger } from "@codebot/logging";

const ROOT = resolve(import.meta.dirname, "..");
const MESSAGES = resolve(ROOT, "packages/i18n/src/messages");
const AGGREGATORS = new Set(["index", "mobile", "source", "shared"]);
const CODE_ROOTS = ["src", "packages", "apps/auth-api/src", "scripts", "crates/tauri-shell/web/src"];
const CODE_EXTENSIONS = /\.(?:ts|tsx)$/;
const RUST_EXTENSIONS = /\.rs$/;
const SKIPPED_DIRECTORIES = new Set(["node_modules", "dist", "build", "out", ".expo"]);
const RELEASED_SOURCE_KEYS = new Set([
  "error.agent.noStartingModel",
  "error.agent.queueEditRejected",
  "error.agent.claudeSandboxUnavailable",
  "error.provider.cliBusyUpdate",
  "error.provider.startStopped",
  "error.backend.taskNotFound",
  "error.backend.taskStillRunning",
  "error.backend.taskClosed",
  "error.backend.taskTitleRequired",
  "error.backend.taskOpenLimitReached",
  "error.backend.taskRemoteUnsupported",
  "error.backend.taskMoveRefused",
  "error.backend.channelHistoryArriving",
  "error.backend.channelHistoryLeadRequired",
  "error.backend.channelRoutingUnreadable",
  "error.backend.channelLeadTimedOut",
  "error.backend.channelRequestMemberRequired",
  "error.backend.recipientHidden",
  "error.provider.customEndpointKeyRefused",
  "error.connector.protonPassPlan",
]);

const logger = createCodeBotLogger("i18n-check");
const failures: string[] = [];

function files(directory: string, match: RegExp): string[] {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = resolve(directory, entry.name);
    if (entry.isDirectory()) return SKIPPED_DIRECTORIES.has(entry.name) ? [] : files(path, match);
    return match.test(entry.name) ? [path] : [];
  });
}

function moduleName(locale: string, path: string): string {
  return relative(resolve(MESSAGES, locale), path).replaceAll(sep, "/").replace(/\.ts$/, "");
}

function isMessage(value: unknown): value is Message {
  if (typeof value === "string") return true;
  return isDynamicRecord(value) && Object.values(value).every((form) => typeof form === "string");
}

async function loadModule(path: string): Promise<Record<string, Message>> {
  const module = await import(path);
  if (!isDynamicRecord(module) || !isDynamicRecord(module.messages)) {
    throw new Error(`${relative(ROOT, path)} does not export \`messages\`.`);
  }
  const messages: Record<string, Message> = {};
  for (const [key, value] of Object.entries(module.messages)) {
    if (isMessage(value)) messages[key] = value;
    else failures.push(`${relative(ROOT, path)}: ${key} is neither text nor plural forms.`);
  }
  return messages;
}

function forms(message: Message): string[] {
  if (typeof message === "string") return [message];
  const plural: PluralMessage = message;
  return [plural.zero, plural.one, plural.two, plural.few, plural.many, plural.other].filter(
    (form): form is string => typeof form === "string",
  );
}

function modulePaths(locale: string): Map<string, string> {
  return new Map(
    files(resolve(MESSAGES, locale), /\.ts$/)
      .map((path) => [moduleName(locale, path), path] as const)
      .filter(([name]) => !AGGREGATORS.has(name)),
  );
}

const english = new Map<string, Record<string, Message>>();
const owner = new Map<string, string>();
for (const [name, path] of modulePaths("en")) {
  const messages = await loadModule(path);
  english.set(name, messages);
  const prefix = `${name.replaceAll("/", ".")}.`;
  for (const key of Object.keys(messages)) {
    if (!key.startsWith(prefix)) failures.push(`en/${name}.ts: ${key} does not start with ${prefix}`);
    const other = owner.get(key);
    if (other) failures.push(`${key} is in both en/${other}.ts and en/${name}.ts.`);
    owner.set(key, name);
  }
}

const locales = readdirSync(MESSAGES, { withFileTypes: true })
  .filter((entry) => entry.isDirectory())
  .map((entry) => entry.name);
for (const locale of locales) {
  if (!TRANSLATED_LOCALES.some((translated) => translated === locale))
    failures.push(
      `packages/i18n/src/messages/${locale} is not a translated locale. The app is English only; see docs/i18n.md.`,
    );
}

for (const [name, messages] of english) {
  if (!name.startsWith("error/") && !name.startsWith("status/")) continue;
  for (const [key, message] of Object.entries(messages)) {
    for (const form of forms(message)) {
      const sample = form.replaceAll("{count}", "2");
      const matches = [...new Set(matchingSourceKeys(sample))];
      if (matches.length !== 1 || matches[0] !== key) {
        failures.push(
          `${key}: its English also matches ${matches.filter((match) => match !== key).join(", ") || "no template"}.`,
        );
      }
    }
  }
}

// The phone app, the extension and the Remote API are in other repositories (README.md#repositories), and use keys of
// the shared catalog. A key that only they name is in i18n-split-repository-keys.json (made from their code at the
// split). Where a checkout of them is next to this repository, its code counts too.
const SPLIT_REPOSITORY_KEYS = new Set<string>(
  JSON.parse(readFileSync(resolve(ROOT, "scripts/i18n-split-repository-keys.json"), "utf8")),
);
const SPLIT_REPOSITORY_ROOTS = [
  "../CodeBot-Phone/apps/mobile/src",
  "../CodeBot-Extension/apps/browser-extension/src",
  "../CodeBot-Servers/remote/api/src",
].filter((root) => existsSync(resolve(ROOT, root)));

const code = [...CODE_ROOTS, ...SPLIT_REPOSITORY_ROOTS]
  .flatMap((root) => files(resolve(ROOT, root), CODE_EXTENSIONS))
  .filter((path) => !path.startsWith(MESSAGES))
  .map((path) => readFileSync(path, "utf8"))
  .join("\n");
// The Rust crates name some keys too (`source_text("dialog.openLinkedFile.open", ..)`).
const rustCode = files(resolve(ROOT, "crates"), RUST_EXTENSIONS)
  .map((path) => readFileSync(path, "utf8"))
  .join("\n");
for (const [key, name] of owner) {
  if (RELEASED_SOURCE_KEYS.has(key) || SPLIT_REPOSITORY_KEYS.has(key)) continue;
  const named = (text: string) => text.includes(`"${key}"`) || text.includes(`'${key}'`) || text.includes(`\`${key}\``);
  if (!named(code) && !named(rustCode)) {
    failures.push(`en/${name}.ts: ${key} is not used. Remove it, or name it as a literal where it renders.`);
  }
}

const report = {
  keys: owner.size,
  locales,
  failures,
};

if (process.argv.includes("--json")) {
  const path = resolve(ROOT, ".codebot-build/i18n-report.json");
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, `${JSON.stringify(report, null, 2)}\n`);
  logger.info(`Wrote ${relative(ROOT, path)}.`);
}

logger.info(`${owner.size} English keys.`);

if (failures.length > 0) {
  logger.error(["The catalogs have problems:", ...failures.map((line) => `  ${line}`)].join("\n"));
  process.exitCode = 1;
}
