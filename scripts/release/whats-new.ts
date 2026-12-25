import { spawnSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { parseArgs } from "node:util";
import type { WhatsNewGroupType, WhatsNewRelease } from "@codebot/ui/features/updates/whats-new";

const REPOSITORY = "ibrahimbisen/CodeBot";
const NOTES_FILE = "src/renderer/src/features/updates/whats-new-releases.json";
const PAGE_SIZE = 100;

type Section = WhatsNewGroupType | "notice";

interface NoteItem {
  section: Section;
  text: string;
}

interface PublishedRelease {
  readonly tag: string;
  readonly date: string;
  readonly text: string;
}

const SECTIONS = new Map<string, Section>([
  ["new", "added"],
  ["also new", "added"],
  ["added", "added"],
  ["improved", "changed"],
  ["changed", "changed"],
  ["also changed", "changed"],
  ["fixed", "fixed"],
  ["also fixed", "fixed"],
  ["after the update", "notice"],
  ["do this after the update", "notice"],
]);

const GROUPS: readonly WhatsNewGroupType[] = ["added", "changed", "fixed"];
const NOTICE = /^(?:for [^.]+, )?update (?:codebot|both|all|each|your) /iu;
const DOWNLOAD_LINE = /^(?:(?:linux|windows): |mac only for now\b)/iu;
const GENERATED_LINE = /^(?:full changelog:|@\S+ made )|\bby @\S+ in https:\/\//iu;
const PLACEHOLDER = /\b(?:TODO|TBD|FIXME)\b/u;

function plainText(line: string): string {
  return line
    .replace(/!\[[^\]]*\]\([^)]*\)/gu, "")
    .replace(/\[([^\]]+)\]\([^)]*\)/gu, "$1")
    .replace(/(\*\*|__|`)(.+?)\1/gu, "$2")
    .replace(/\s+/gu, " ")
    .trim();
}

function upperFirst(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

function sectionOf(label: string): Section | undefined {
  return SECTIONS.get(label.replace(/:$/u, "").trim().toLowerCase());
}

function noteItems(text: string): NoteItem[] {
  const items: NoteItem[] = [];
  let section: Section = "changed";
  let open: NoteItem | undefined;
  for (const raw of text.replace(/<!--[\s\S]*?-->/gu, "").split(/\r?\n/u)) {
    const heading = /^\s*#{1,6}\s+(.+)$/u.exec(raw)?.[1];
    const bullet = /^\s*[-*•]\s+(.+)$/u.exec(raw)?.[1];
    const line = plainText(heading ?? bullet ?? raw);
    if (!line) {
      open = undefined;
      continue;
    }
    if (heading !== undefined || (bullet === undefined && (line.endsWith(":") || sectionOf(line)))) {
      section = sectionOf(line) ?? "changed";
      open = undefined;
      continue;
    }
    if (bullet === undefined && open) {
      open.text = `${open.text} ${line}`;
      continue;
    }
    const label = /^([\p{L} ]+):\s+(.+)$/u.exec(line);
    const labelled = label?.[1] ? sectionOf(label[1]) : undefined;
    open = {
      section: labelled ?? section,
      text: upperFirst(labelled && label?.[2] ? label[2] : line),
    };
    if (GENERATED_LINE.test(line) || (bullet === undefined && DOWNLOAD_LINE.test(line))) continue;
    items.push(open);
  }
  return items.map((item) => (NOTICE.test(item.text) ? { ...item, section: "notice" } : item));
}

export function releaseEntry(version: string, date: string, text: string): WhatsNewRelease {
  const items = noteItems(text);
  const texts = (section: Section) => items.filter((item) => item.section === section).map((item) => item.text);
  return {
    version,
    date,
    notices: texts("notice"),
    groups: GROUPS.map((type) => ({ type, items: texts(type) })).filter((group) => group.items.length > 0),
  };
}

export function noteProblems(text: string): string[] {
  const entry = releaseEntry("0.0.0", "2000-01-01", text);
  const items = [...entry.notices, ...entry.groups.flatMap((group) => group.items)];
  return [
    ...(entry.groups.length === 0 ? ["The notes name nothing that is new, improved or fixed."] : []),
    ...items.filter((item) => PLACEHOLDER.test(item)).map((item) => `This item is not written yet: ${item}`),
  ];
}

function versionParts(version: string): [number, number, number] | undefined {
  const match = /^v?(\d+)\.(\d+)\.(\d+)$/u.exec(version);
  return match ? [Number(match[1]), Number(match[2]), Number(match[3])] : undefined;
}

function compareVersions(left: string, right: string): number {
  const a = versionParts(left) ?? [0, 0, 0];
  const b = versionParts(right) ?? [0, 0, 0];
  return a[0] - b[0] || a[1] - b[1] || a[2] - b[2];
}

export function mergeEntries(
  bundled: readonly WhatsNewRelease[],
  added: readonly WhatsNewRelease[],
): WhatsNewRelease[] {
  const entries = new Map([...bundled, ...added].map((entry) => [entry.version, entry]));
  return [...entries.values()].sort((a, b) => compareVersions(b.version, a.version));
}

export function missingReleases(
  bundled: readonly WhatsNewRelease[],
  published: readonly PublishedRelease[],
  version: string,
): WhatsNewRelease[] {
  const newest = bundled[0]?.version ?? "0.0.0";
  return published
    .filter(({ tag }) => versionParts(tag) && compareVersions(tag, newest) > 0 && compareVersions(tag, version) <= 0)
    .map(({ tag, date, text }) => releaseEntry(tag.replace(/^v/u, ""), date, text))
    .filter((entry) => entry.groups.length > 0 || entry.notices.length > 0);
}

function localDate(time: Date): string {
  const part = (value: number) => String(value).padStart(2, "0");
  return `${time.getFullYear()}-${part(time.getMonth() + 1)}-${part(time.getDate())}`;
}

function fail(message: string): never {
  process.stderr.write(`whats-new: ${message}\n`);
  process.exit(1);
}

function readPublished(repository: string, newest: string): PublishedRelease[] {
  const published: PublishedRelease[] = [];
  for (let page = 1; ; page += 1) {
    const listed = spawnSync(
      "gh",
      [
        "api",
        `repos/${repository}/releases?per_page=${PAGE_SIZE}&page=${page}`,
        "--jq",
        '.[]|{tag:.tag_name,time:(if .draft or .prerelease then null else .published_at end),text:(.body // "")}',
      ],
      { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 },
    );
    if (listed.status !== 0) throw new Error(listed.stderr?.trim() || "gh did not answer.");
    const releases = listed.stdout
      .split("\n")
      .filter((line) => line.length > 0)
      .map((line): { tag: string; time: string | null; text: string } => JSON.parse(line));
    for (const { tag, time, text } of releases) {
      if (time) published.push({ tag, date: localDate(new Date(time)), text });
    }
    if (releases.length < PAGE_SIZE || releases.every(({ tag }) => compareVersions(tag, newest) <= 0)) return published;
  }
}

function countText(entry: WhatsNewRelease): string {
  const counts = entry.groups.map((group) => `${group.items.length} ${group.type}`);
  if (entry.notices.length > 0) counts.push(`${entry.notices.length} to do after the update`);
  return counts.join(", ");
}

function check(argv: string[]): void {
  const { values } = parseArgs({ args: argv, options: { notes: { type: "string" } }, strict: true });
  if (!values.notes) fail("Usage: check --notes <file>");
  const text = readFileSync(values.notes, "utf8");
  const problems = noteProblems(text);
  if (problems.length > 0) fail(problems.join("\n"));
  const entry = releaseEntry("0.0.0", "2000-01-01", text);
  const titles: Record<WhatsNewGroupType, string> = { added: "New", changed: "Improved", fixed: "Fixed" };
  const lines = [
    ...entry.notices.map((notice) => `  Do this after the update: ${notice}`),
    ...entry.groups.flatMap((group) => group.items.map((item) => `  ${titles[group.type]}: ${item}`)),
  ];
  process.stdout.write(`"What's new" of this version:\n${lines.join("\n")}\n`);
}

function write(argv: string[]): void {
  const { values } = parseArgs({
    args: argv,
    options: {
      version: { type: "string" },
      notes: { type: "string" },
      date: { type: "string" },
      file: { type: "string", default: NOTES_FILE },
      repository: { type: "string", default: REPOSITORY },
    },
    strict: true,
  });
  const { version, notes, file, repository } = values;
  if (!version || !versionParts(version)) fail("Usage: write --version <x.y.z> [--notes <file>] [--file <json>]");
  const bundled: WhatsNewRelease[] = JSON.parse(readFileSync(file, "utf8"));
  const added: WhatsNewRelease[] = [];
  try {
    added.push(...missingReleases(bundled, readPublished(repository, bundled[0]?.version ?? "0.0.0"), version));
  } catch (error) {
    process.stderr.write(`whats-new: The published notes are left out. ${String(error)}\n`);
  }
  if (notes) {
    const text = readFileSync(notes, "utf8");
    const problems = noteProblems(text);
    if (problems.length > 0) fail(problems.join("\n"));
    added.push(releaseEntry(version, values.date ?? localDate(new Date()), text));
  }
  const entries = mergeEntries(bundled, added);
  writeFileSync(file, `${JSON.stringify(entries, null, 2)}\n`);
  for (const entry of added) process.stdout.write(`"What's new" of ${entry.version}: ${countText(entry)}\n`);
  if (entries[0]?.version !== version) process.stdout.write(`"What's new" has nothing for ${version}.\n`);
}

function main(): void {
  const [command, ...rest] = process.argv.slice(2);
  if (command === "check") check(rest);
  else if (command === "write") write(rest);
  else fail("Usage: bun scripts/release/whats-new.ts check|write ...");
}

if (import.meta.main) main();
