import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { SETTING_LINK_IDS, SETTING_LINK_ITEM_TYPE_PREFIX, SETTING_LINK_SCOPES } from "@codebot/contracts/ipc";

const here = dirname(fileURLToPath(import.meta.url));
const source = join(here, "..", "..", "..", "src", "backend", "agent", "setting-links.ts");
const probe = join(dirname(source), `setting-links.probe-${process.pid}.ts`);
const output = join(here, "..", "src", "tools", "data", "setting-links.json");

writeFileSync(
  probe,
  `${readFileSync(source, "utf8")}\nexport { SETTING_LINKS as __links, SERVER_PLACES as __serverPlaces, CHAT_PLACES as __chatPlaces, PROVIDER_WORDS as __providerWords, ACCOUNT_WORDS as __accountWords, SERVER_TERMS as __serverTerms, ACCESS_LEVEL_NAMES as __accessLevelNames };\n`,
);
try {
  const module = await import(probe);
  const data = {
    itemTypePrefix: SETTING_LINK_ITEM_TYPE_PREFIX,
    ids: SETTING_LINK_IDS,
    scopes: SETTING_LINK_SCOPES,
    links: module.__links,
    serverPlaces: module.__serverPlaces,
    chatPlaces: module.__chatPlaces,
    providerWords: module.__providerWords,
    accountWords: module.__accountWords,
    serverTerms: module.__serverTerms,
    accessLevelNames: module.__accessLevelNames,
  };
  const text = `${JSON.stringify(data, null, 1)}\n`;
  if (process.argv.includes("--check")) {
    if (readFileSync(output, "utf8") !== text) {
      console.error("setting-links.json is stale: run bun crates/agent-host/tools/gen-setting-links.ts");
      process.exit(1);
    }
  } else writeFileSync(output, text);
} finally {
  rmSync(probe, { force: true });
}
