// The inventory of the Team API routes. The source is the Rust code: every `"/v1/..."` string of a crate (the routes
// that the host serves, and the paths that the app sends to a joined server). `routes.known.json` tags each one:
// "read" (the connection test sends it as each role), "write" (the test never sends it) or "skip" (not a route).
// A route in the code without a tag, or a tag without a route, fails `scripts/server-connection-routes.test.ts`.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";

export const REPO = resolve(import.meta.dirname, "../..");
export type RouteTag = "read" | "write" | "skip";
export type RouteTable = Record<string, RouteTag>;
export const KNOWN_FILE = join(import.meta.dirname, "routes.known.json");

/** The paths of the Rust code, with the crates that name them. */
export function scanRoutes(repo = REPO): Map<string, Set<string>> {
  const found = new Map<string, Set<string>>();
  const walk = (dir: string, crate: string) => {
    for (const name of readdirSync(dir)) {
      const full = join(dir, name);
      if (statSync(full).isDirectory()) {
        if (name === "tests" || name === "target" || name === "node_modules") continue;
        walk(full, crate);
        continue;
      }
      if (!name.endsWith(".rs") || name === "tests.rs" || name.endsWith("_tests.rs")) continue;
      let text = readFileSync(full, "utf8");
      const cut = text.indexOf("#[cfg(test)]");
      if (cut >= 0) text = text.slice(0, cut);
      for (const match of text.matchAll(/"(\/v1\/[a-zA-Z0-9/_.-]*)"/gu)) {
        const path = match[1] ?? "";
        const crates = found.get(path) ?? new Set<string>();
        crates.add(crate);
        found.set(path, crates);
      }
    }
  };
  const crates = join(repo, "crates");
  for (const crate of readdirSync(crates)) {
    const source = join(crates, crate, "src");
    if (statSync(join(crates, crate)).isDirectory() && existsDir(source)) walk(source, crate);
  }
  return found;
}

function existsDir(path: string): boolean {
  try {
    return statSync(path).isDirectory();
  } catch {
    return false;
  }
}

/** The routes that the host itself calls passive (no use of the client): reads and reports. */
export function passiveRoutes(repo = REPO): string[] {
  const text = readFileSync(join(repo, "crates/host/src/client_use.rs"), "utf8");
  const block = /const PASSIVE_ROUTES[^=]*=\s*&\[([\s\S]*?)\];/u.exec(text)?.[1] ?? "";
  return [...block.matchAll(/"(\/v1\/[^"]+)"/gu)].map((match) => match[1] ?? "");
}

function getRoutesOf(text: string): string[] {
  const named = new Map(
    [...text.matchAll(/const ([A-Z0-9_]+): &str = "(\/v1\/[^"]+)"/gu)].map((match) => [match[1] ?? "", match[2] ?? ""]),
  );
  return [...text.matchAll(/\("GET",\s*(?:"(\/v1\/[^"]+)"|([A-Z0-9_]+))/gu)]
    .map((match) => match[1] ?? named.get(match[2] ?? "") ?? "")
    .filter((path) => path !== "");
}

/** The routes that the host dispatches for GET. */
export function getRoutes(repo = REPO): string[] {
  const out = new Set<string>();
  const walk = (dir: string) => {
    for (const name of readdirSync(dir)) {
      const full = join(dir, name);
      if (statSync(full).isDirectory()) walk(full);
      else if (name.endsWith(".rs")) for (const path of getRoutesOf(readFileSync(full, "utf8"))) out.add(path);
    }
  };
  walk(join(repo, "crates/host/src"));
  return [...out];
}

const READ_SUFFIX = /\/(list|status|state|overview|summary|snapshot)$/u;

/** The first tag of a route that the code has but the table does not. A person may change it. */
export function suggestedTag(path: string, passive: Set<string>, gets: Set<string>): RouteTag {
  if (path === "/v1/" || path.endsWith("/") || /\/v1\/(something-new)$/u.test(path)) return "skip";
  if (passive.has(path) || gets.has(path) || READ_SUFFIX.test(path)) return "read";
  return "write";
}

export function readTable(): RouteTable {
  const parsed = JSON.parse(readFileSync(KNOWN_FILE, "utf8"));
  const table: RouteTable = {};
  if (isDynamicRecord(parsed))
    for (const [path, tag] of Object.entries(parsed))
      if (tag === "read" || tag === "write" || tag === "skip") table[path] = tag;
  return table;
}

export function readRoutes(table = readTable()): string[] {
  return Object.entries(table)
    .filter(([, tag]) => tag === "read")
    .map(([path]) => path)
    .sort();
}

/** The Server settings section of a route (by its path), for the report. */
export function sectionOf(path: string): string {
  const rules: Array<[RegExp, string]> = [
    [/^\/v1\/(compatibility|identity|me|team\/(presence|logo))/u, "General"],
    [/^\/v1\/admin\/(providers|provider-|custom-provider|acp-registry)/u, "Providers"],
    [/^\/v1\/admin\/host\/(personality|time-zone|turn|name)/u, "Personality"],
    [/^\/v1\/admin\/agents\/(defaults|settings|session|new-chat|task-limit|backup)/u, "Agent defaults"],
    [/memor/u, "Memory"],
    [/^\/v1\/(vault|admin\/vault)/u, "Vault"],
    [/^\/v1\/admin\/browser/u, "Browser profiles"],
    [/^\/v1\/team\/(members|invites|sessions)/u, "Members"],
    [/^\/v1\/(admin\/host\/borrow|host\/borrow)/u, "Sharing"],
    [/^\/v1\/(admin\/storage|storage|admin\/host\/machine)/u, "Storage"],
    [/^\/v1\/admin\/host\/(update|version)/u, "Updates"],
    [/^\/v1\/(remote-desktop|remote-screen|host\/remote)/u, "Remote desktop"],
    [/^\/v1\/(browser|admin\/browser)/u, "Browser"],
    [/^\/v1\/(channels|direct|messages)/u, "Chats"],
    [/^\/v1\/(agents|admin\/agents)/u, "Agents"],
    [/^\/v1\/(projects|explorer)/u, "Projects and files"],
    [/usage/u, "Usage"],
  ];
  return rules.find(([pattern]) => pattern.test(path))?.[1] ?? "Other";
}
