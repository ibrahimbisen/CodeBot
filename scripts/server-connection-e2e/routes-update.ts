// Writes `routes.known.json`: keeps each tag that a person set, adds the new routes with a first tag, and drops the
// routes that the code no longer has. Run: `bun scripts/server-connection-e2e/routes-update.ts`.
import { writeFileSync } from "node:fs";
import { getRoutes, KNOWN_FILE, passiveRoutes, type RouteTable, readTable, scanRoutes, suggestedTag } from "./routes";

const found = scanRoutes();
const passive = new Set(passiveRoutes());
const gets = new Set(getRoutes());
let old: RouteTable = {};
try {
  old = readTable();
} catch {
  old = {};
}
const next: RouteTable = {};
for (const path of [...found.keys()].sort()) next[path] = old[path] ?? suggestedTag(path, passive, gets);
writeFileSync(KNOWN_FILE, `${JSON.stringify(next, null, 2)}\n`);
const count = (tag: string) => Object.values(next).filter((value) => value === tag).length;
process.stdout.write(
  `${Object.keys(next).length} routes: ${count("read")} read, ${count("write")} write, ${count("skip")} skip\n`,
);
