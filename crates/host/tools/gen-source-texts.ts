// Writes src/source_texts.json: the English source texts (`packages/i18n/src/messages/en/source.ts`) of the families
// this crate uses (`PREFIXES`), sorted by key. Run after a change of the catalog (a test compares the texts):
//   ~/Developer/heavy-lock.sh ~/.bun/bin/bun crates/host/tools/gen-source-texts.ts
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { source } from "../../../packages/i18n/src/messages/en/source";

export const PREFIXES = [
  "error.agent.",
  "error.app.",
  "error.auth.",
  "error.backend.",
  "error.chat.",
  "error.explorer.",
  "error.host.",
  "error.mcp.",
  "error.project.",
  "error.remote.",
  "error.skill.",
  "error.slash.",
  "error.storage.",
  "error.team.",
  "error.vault.",
  "error.workflow.",
  "status.host.",
  "status.remote.",
];

const entries = Object.entries(source)
  .filter(([key]) => PREFIXES.some((prefix) => key.startsWith(prefix)))
  .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
const target = join(import.meta.dirname, "..", "src", "source_texts.json");
writeFileSync(target, `${JSON.stringify(Object.fromEntries(entries), null, 1)}\n`);
process.stdout.write(`${entries.length} texts -> ${target}\n`);
