import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  decodeGuestDecisions,
  decodeGuestScope,
  guestEventRow,
  guestPathMatches,
  guestRouteRow,
  guestUpgradeRow,
} from "../packages/contracts/src/team-protocol/guest-v1";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const DECISIONS = "scripts/fixtures/guest-decisions.json";
const SCOPE_TS = "packages/contracts/src/team-protocol/guest-scope.json";
const SCOPE_RUST = "crates/team/data/guest-scope.json";
const REPORT = ".codebot-build/guest-decisions/report.json";
const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE"];
const problems: string[] = [];
const notes: string[] = [];

function text(path: string): string {
  return readFileSync(join(root, path), "utf8");
}

function walk(folder: string, keep: (path: string) => boolean, found: string[] = []): string[] {
  const base = join(root, folder);
  if (!existsSync(base)) return found;
  for (const name of readdirSync(base).sort()) {
    const path = `${folder}/${name}`;
    if (name === "node_modules" || name === "fixtures" || name === "target") continue;
    if (statSync(join(root, path)).isDirectory()) walk(path, keep, found);
    else if (keep(path)) found.push(path);
  }
  return found;
}

const isTsSource = (path: string) => path.endsWith(".ts") && !path.endsWith(".test.ts") && !path.endsWith(".d.ts");
const isRustSource = (path: string) => path.endsWith(".rs");

function rustCode(path: string): string {
  const source = text(path);
  const end = source.indexOf("#[cfg(test)]");
  return end < 0 ? source : source.slice(0, end);
}

export function shape(raw: string): string | null {
  const bare = raw.split("?")[0] ?? "";
  if (!bare.startsWith("/v1/") || bare.endsWith("/")) return null;
  const parts = bare
    .replace(/\$\{[^}]*\}/gu, ":p")
    .replace(/\{[^}]*\}/gu, ":p")
    .split("/")
    .map((part) => (part.startsWith(":") ? ":p" : part));
  const joined = parts.join("/");
  return /^[A-Za-z0-9/_:.-]+$/u.test(joined) ? joined : null;
}

function covers(key: string, path: string): boolean {
  const left = key.split("/");
  const right = path.split("/");
  return (
    left.length === right.length &&
    left.every((part, index) => part === right[index] || part === ":p" || right[index] === ":p")
  );
}

function tsRoutes(): Map<string, string> {
  const files = [
    ...walk("packages/contracts/src", isTsSource),
    ...walk("src/main/team-api", isTsSource),
    "src/main/team-api-server.ts",
    "src/main/remote-screen-gateway.ts",
    "src/main/browser-view-gateway.ts",
  ];
  const found = new Map<string, string>();
  for (const file of files) {
    for (const match of text(file).matchAll(/["'`](\/v1\/[A-Za-z0-9/_:.${}()-]*)/gu)) {
      const path = shape(match[1] ?? "");
      if (path && !found.has(path)) found.set(path, file);
    }
  }
  return found;
}

function rustRoutes(): Map<string, string> {
  const files = [...walk("crates/host/src", isRustSource), ...walk("crates/team/src", isRustSource)];
  const found = new Map<string, string>();
  for (const file of files) {
    for (const match of rustCode(file).matchAll(/"(\/v1\/[A-Za-z0-9_\-/{}.:]*)"/gu)) {
      const path = shape(match[1] ?? "");
      if (path && !found.has(path)) found.set(path, file);
    }
  }
  return found;
}

const NAME = /^[a-z]+(-[a-z]+)*$/u;
const OPTIONAL_EVENT_NAME = /-(changed|typing|completed|command|alert|restart|appearance|reminder)$|^live-voice$/u;

function names(source: string, pattern: RegExp, accept: (name: string) => boolean = () => true): string[] {
  return [...source.matchAll(pattern)].map((match) => match[1] ?? "").filter((name) => NAME.test(name) && accept(name));
}

function tsEvents(): Map<string, string> {
  const found = new Map<string, string>();
  const add = (list: string[], file: string) => {
    for (const name of list) if (!found.has(name)) found.set(name, file);
  };
  const typeLiteral = /\btype: "([a-z-]+)"/gu;
  const agentEvents = "packages/contracts/src/ipc-agent-events.ts";
  add(names(text(agentEvents), typeLiteral), agentEvents);
  const teamHost = "packages/contracts/src/ipc-team-host.ts";
  add(
    names(text(teamHost), typeLiteral, (name) => name.startsWith("team-")),
    teamHost,
  );
  const projects = "packages/contracts/src/team-protocol/projects-v1.ts";
  add(names(text(projects), typeLiteral), projects);
  const server = "src/main/team-api-server.ts";
  add(
    names(
      text(server),
      typeLiteral,
      (name) => OPTIONAL_EVENT_NAME.test(name) || name.startsWith("team-") || name.startsWith("project"),
    ),
    server,
  );
  const optional = text("packages/contracts/src/team-protocol/optional-events.ts");
  for (const match of optional.matchAll(/from "\.\/([a-z0-9-]+)"/gu)) {
    const file = `packages/contracts/src/team-protocol/${match[1]}.ts`;
    if (!existsSync(join(root, file))) continue;
    const source = text(file);
    add(names(source, /_EVENT = "([a-z-]+)"/gu), file);
    add(
      names(source, typeLiteral, (name) => OPTIONAL_EVENT_NAME.test(name)),
      file,
    );
    add(
      names(source, /value\.type [!=]== "([a-z-]+)"/gu, (name) => OPTIONAL_EVENT_NAME.test(name)),
      file,
    );
  }
  return found;
}

function rustEvents(): Map<string, string> {
  const found = new Map<string, string>();
  const add = (list: string[], file: string) => {
    for (const name of list) if (!found.has(name)) found.set(name, file);
  };
  const agentFile = "crates/team/src/agent_events.rs";
  const agent = text(agentFile);
  const start = agent.indexOf("pub fn is_agent_event");
  const end = agent.indexOf("\n}\n", start);
  for (const line of agent.slice(start, end).split("\n")) {
    const trimmed = line.trimStart();
    if (!trimmed.startsWith('"') || !(trimmed.includes("=>") || trimmed.trimEnd().endsWith("|"))) continue;
    add(names(trimmed.split("=>")[0] ?? "", /"([a-z-]+)"/gu), agentFile);
  }
  add(names(rustCode("crates/host/src/api_events.rs"), /"type": "([a-z-]+)"/gu), "crates/host/src/api_events.rs");
  add(names(rustCode("crates/team/src/events.rs"), /with_type\("([a-z-]+)"/gu), "crates/team/src/events.rs");
  return found;
}

function tsSendFunctions(): string[] {
  const names = new Set<string>();
  let current = "";
  for (const line of text("src/main/team-api-server.ts").split("\n")) {
    const header = /^ {2}(?:async |readonly )?(#?[A-Za-z0-9_]+)\s*(?:\(|=)/u.exec(line);
    if (header) current = header[1] ?? "";
    if (current && /\bclient\.send\(|\.send\(JSON|#sendToMembers\(/u.test(line) && !line.includes("socket.write"))
      names.add(current);
  }
  return [...names].sort();
}

function rustSendFunctions(): string[] {
  const names = new Set<string>();
  for (const file of ["crates/host/src/api_events.rs", "crates/host/src/api_server.rs"]) {
    let current = "";
    for (const line of rustCode(file).split("\n")) {
      const trimmed = line
        .trimStart()
        .replace(/^pub(\([a-z]+\))? /u, "")
        .replace(/^async /u, "");
      const header = /^fn ([A-Za-z0-9_]+)/u.exec(trimmed);
      if (header) current = header[1] ?? "";
      const sends = /\.send_text\(|\bsend_each\(|\bsend_to_session\(|\bsend_to_members\(|\bbroadcast_agent_event\(/u;
      if (current && sends.test(line)) names.add(current);
    }
  }
  return [...names].sort();
}

function upgradeFiles(): string[] {
  const found: string[] = [];
  for (const file of walk("src/main", isTsSource)) {
    if (/\.on\("upgrade"|handleUpgrade\(|new WebSocketServer\(/u.test(text(file))) found.push(file);
  }
  for (const file of walk("crates", isRustSource)) {
    if (file.includes("/tests/")) continue;
    if (/accept_socket(_up_to)?\(|refused_upgrade\(/u.test(rustCode(file))) found.push(file);
  }
  return found.sort();
}

function pushFiles(): string[] {
  const marker = /notificationForAgentEvent|still_reaches|sideThreadOfTurn|LiveActivityPushService/u;
  const found: string[] = [];
  for (const file of walk("src/main", isTsSource)) if (marker.test(text(file))) found.push(file);
  for (const file of walk("crates/agent-host/src", isRustSource)) if (marker.test(rustCode(file))) found.push(file);
  return found.sort();
}

function sameSet(label: string, wanted: string[], decided: string[]): void {
  const missing = wanted.filter((name) => !decided.includes(name));
  if (missing.length) problems.push(`${label}: no decision for ${missing.join(", ")}`);
  const stale = decided.filter((name) => !wanted.includes(name));
  if (stale.length) problems.push(`${label}: decision with no code for ${stale.join(", ")}`);
}

const scopeText = text(SCOPE_TS);
if (scopeText !== text(SCOPE_RUST)) problems.push(`${SCOPE_TS} and ${SCOPE_RUST} are not byte-equal`);
const scope = decodeGuestScope(JSON.parse(scopeText));
const decisions = decodeGuestDecisions(JSON.parse(text(DECISIONS)));

const decisionWords = new Set(["closed", "public", "open"]);
for (const table of [decisions.routes, decisions.planned]) {
  for (const [key, word] of Object.entries(table)) {
    if (!decisionWords.has(word)) problems.push(`route decision ${key}: unknown word ${word}`);
  }
}

const rowShape = (path: string) =>
  path
    .split("/")
    .map((part) => (part.startsWith(":") ? ":p" : part))
    .join("/");

const inventory = { ts: tsRoutes(), rust: rustRoutes() };
const stats = { routesTs: inventory.ts.size, routesRust: inventory.rust.size };
const union = new Map<string, string>([...inventory.ts, ...inventory.rust]);
const instances = decisions.instances;
for (const [instance, pattern] of Object.entries(instances)) {
  if (!(pattern in decisions.routes))
    problems.push(`instance ${instance} names a pattern with no decision: ${pattern}`);
  else if (!covers(pattern, instance) || instance in decisions.routes)
    problems.push(`instance ${instance} does not fit its pattern ${pattern}, or has its own decision`);
}
for (const [host, found] of Object.entries(inventory)) {
  const missing = [...found].filter(
    ([path]) => !(path in decisions.routes) && !(path in decisions.planned) && !(path in instances),
  );
  if (missing.length)
    problems.push(
      `${host} routes with no guest decision:\n  ${missing.map(([path, file]) => `${path} (${file})`).join("\n  ")}`,
    );
}
for (const key of Object.keys(decisions.planned)) {
  if (key in decisions.routes) problems.push(`planned route is also decided: ${key}`);
  if (union.has(key)) notes.push(`planned route is now in the code, its rows stay closed until moved: ${key}`);
}

let staleClosed = 0;
for (const [key, word] of Object.entries(decisions.routes)) {
  if (union.has(key)) continue;
  if (word === "open") problems.push(`open route decision with no route in the code: ${key}`);
  else staleClosed += 1;
}
if (staleClosed) notes.push(`${staleClosed} closed route decisions match no route in the code`);

const activeRows = scope.routes.filter((row) => !row.planned);
const plannedRows = scope.routes.filter((row) => row.planned);
const tables: [Record<string, string>, typeof activeRows][] = [
  [decisions.routes, activeRows],
  [decisions.planned, plannedRows],
];
for (const [table, rows] of tables) {
  for (const [key, word] of Object.entries(table)) {
    const own = rows.filter((row) => rowShape(row.path) === key);
    if (word === "open" && own.length === 0) problems.push(`open decision with no scope row: ${key}`);
    if (word !== "open" && own.length > 0) problems.push(`${word} decision with a scope row: ${key}`);
    if (table === decisions.planned) continue;
    const concrete = key.replace(/:p/gu, "x");
    const hits = METHODS.filter((method) => guestRouteRow(scope, method, concrete) !== null);
    if (word === "open" && hits.length === 0)
      problems.push(`open decision that the gate function does not open: ${key}`);
    if (word !== "open" && hits.length > 0)
      problems.push(`${word} decision that the gate function opens (${hits.join(",")}): ${key}`);
  }
}
for (const row of scope.routes) {
  const table = row.planned ? decisions.planned : decisions.routes;
  if (table[rowShape(row.path)] !== "open") problems.push(`scope row ${row.method} ${row.path} has no open decision`);
  if (row.allow && !row.bodyField) problems.push(`scope row ${row.method} ${row.path} has allow but no bodyField`);
  const twice = scope.routes.some(
    (other) =>
      other !== row &&
      other.planned === row.planned &&
      other.method === row.method &&
      rowShape(other.path) === rowShape(row.path),
  );
  if (twice) problems.push(`scope row ${row.method} ${row.path} is twice in the scope`);
}

const events = { ts: tsEvents(), rust: rustEvents() };
const eventDecisions = { ...decisions.events, ...decisions.plannedEvents };
for (const [host, found] of Object.entries(events)) {
  const missing = [...found.keys()].filter((type) => !(type in eventDecisions));
  if (missing.length) problems.push(`${host} events with no guest decision: ${missing.join(", ")}`);
}
const allEventTypes = new Set([...events.ts.keys(), ...events.rust.keys()]);
for (const [type, word] of Object.entries(decisions.events)) {
  if (!allEventTypes.has(type)) problems.push(`event decision with no event in the code: ${type}`);
  if (word === "open" && !guestEventRow(scope, type)) problems.push(`open event decision with no scope row: ${type}`);
  if (word !== "open" && guestEventRow(scope, type)) problems.push(`closed event decision with a scope row: ${type}`);
}
for (const [type, word] of Object.entries(decisions.plannedEvents)) {
  if (allEventTypes.has(type)) problems.push(`planned event ${type} is in the code: move it to events`);
  if (guestEventRow(scope, type)) problems.push(`planned event ${type} is active in the scope`);
  if (word === "open" && !scope.events.some((row) => row.planned && row.type === type))
    problems.push(`open planned event with no planned scope row: ${type}`);
}
for (const row of scope.events) {
  const table = row.planned ? decisions.plannedEvents : decisions.events;
  if (table[row.type] !== "open") problems.push(`scope event row ${row.type} has no open decision`);
}

sameSet("send functions (TypeScript)", tsSendFunctions(), Object.keys(decisions.sends.ts));
sameSet("send functions (Rust)", rustSendFunctions(), Object.keys(decisions.sends.rust));
sameSet("upgrade files", upgradeFiles(), Object.keys(decisions.upgradeFiles));
sameSet("push files", pushFiles(), Object.keys(decisions.pushFiles));

for (const [path, word] of Object.entries(decisions.upgradePaths)) {
  const row = guestUpgradeRow(scope, path);
  if (word === "open" && !row) problems.push(`open upgrade path with no scope row: ${path}`);
  if (word !== "open" && row) problems.push(`${word} upgrade path with a scope row: ${path}`);
}
for (const row of scope.upgrades) {
  if (decisions.upgradePaths[row.path] !== "open") problems.push(`scope upgrade row ${row.path} has no open decision`);
}
for (const path of ["/v1/events", "/v1/remote-screen/sessions/:p/stream", "/v1/browser/view/sessions/:p/stream"]) {
  if (!(path in decisions.upgradePaths)) problems.push(`upgrade path with no decision: ${path}`);
}
for (const [path, word] of Object.entries(decisions.upgradePaths)) {
  if (path.includes("**")) continue;
  const concrete = path.replace(/:p/gu, "x");
  if (word === "open" && !guestPathMatches(path, concrete))
    problems.push(`upgrade path does not match itself: ${path}`);
}

const count = (table: Record<string, string>, word: string) =>
  Object.values(table).filter((value) => value === word).length;
const report = {
  checkedAt: new Date().toISOString(),
  routes: {
    inCodeTs: stats.routesTs,
    inCodeRust: stats.routesRust,
    decided: Object.keys(decisions.routes).length,
    open: count(decisions.routes, "open"),
    closed: count(decisions.routes, "closed"),
    public: count(decisions.routes, "public"),
    planned: Object.keys(decisions.planned).length,
  },
  events: {
    inCodeTs: events.ts.size,
    inCodeRust: events.rust.size,
    decided: Object.keys(decisions.events).length,
    open: count(decisions.events, "open"),
    closed: count(decisions.events, "closed"),
    planned: Object.keys(decisions.plannedEvents).length,
  },
  sends: { ts: Object.keys(decisions.sends.ts).length, rust: Object.keys(decisions.sends.rust).length },
  upgradeFiles: Object.keys(decisions.upgradeFiles).length,
  upgradePaths: Object.keys(decisions.upgradePaths).length,
  pushFiles: Object.keys(decisions.pushFiles).length,
  notes,
  problems,
};
mkdirSync(join(root, dirname(REPORT)), { recursive: true });
writeFileSync(join(root, REPORT), `${JSON.stringify(report, null, 2)}\n`);

const out = (line: string) => process.stdout.write(`${line}\n`);
const fail = (line: string) => process.stderr.write(`${line}\n`);

if (process.argv.includes("--inventory")) {
  out(
    JSON.stringify({
      routes: [...union.keys()].sort(),
      events: [...allEventTypes].sort(),
      sendsTs: tsSendFunctions(),
      sendsRust: rustSendFunctions(),
      upgradeFiles: upgradeFiles(),
      pushFiles: pushFiles(),
    }),
  );
} else {
  out(JSON.stringify(report, null, 2));
}
if (problems.length > 0) {
  fail(
    `guest decisions check FAILED with ${problems.length} problem(s) (report: ${relative(root, join(root, REPORT))})`,
  );
  for (const problem of problems) fail(`- ${problem}`);
  process.exit(1);
}
out("guest decisions check passed");
