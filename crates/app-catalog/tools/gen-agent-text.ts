// biome-ignore-all lint: generator script, run by hand with bun.
import { writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { en } from "../../../packages/i18n/src/messages/en/index";
import { source } from "../../../packages/i18n/src/messages/en/source";

const PREFIXES = ["error.import.", "error.marketplace.", "error.skill.", "error.team.leftover"] as const;

const KEYS = [
  "dialog.chooseAgentExport",
  "dialog.chooseSkill",
  "dialog.chooseHermesFolder",
  "dialog.filter.agentExports",
  "dialog.filter.skillPackages",
  "dialog.saveExportSkill",
  "dialog.saveTransfer",
  "dialog.chooseTransfer",
  "dialog.filter.transfer",
  "error.app.notReady",
  "error.team.agentImportUnsupported",
  "error.team.hermesImportUnsupported",
  "error.team.instanceTransferUnsupported",
  "error.team.logoInvalid",
  "error.storage.unreadableFile",
] as const;

const catalog = { ...(en as Record<string, unknown>), ...(source as Record<string, unknown>) };
const texts: Record<string, unknown> = {};
const keys = [...KEYS, ...Object.keys(catalog).filter((key) => PREFIXES.some((prefix) => key.startsWith(prefix)))];
for (const key of [...new Set(keys)].sort()) {
  const text = catalog[key];
  if (typeof text !== "string" && (typeof text !== "object" || text === null))
    throw new Error(`no source text for ${key}`);
  texts[key] = text;
}
const out = join(dirname(fileURLToPath(import.meta.url)), "..", "src", "data", "agent-text.json");
writeFileSync(out, `${JSON.stringify(texts, null, 2)}\n`);
console.log(`wrote ${Object.keys(texts).length} texts to ${out}`);
