// biome-ignore-all lint: fixture recorder script, run by hand with bun; it feeds loose JSON to the code under test.
// Records tests/fixtures/tools.json from the REAL TypeScript: the SQL rules (`checkAgentSql`, `checkAgentParameters`,
// `schemaChange`), the data tools (`handleDataTool`), the sidebar tools (`handleSidebarTool`) and the local skill tools
// (`runLocalSkillTool`), with their zod argument errors (`error.message`, `profileAgentToolErrorMessage`).
// The tool handlers run on fakes that log every call; the Rust replay answers the same calls from the recording.
// Run from the repo root:  bun crates/runtime/tools/record-tools.ts
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { Effect, Result } from "effect";
import { z } from "zod";
import { INPUT_LIMITS } from "../../../packages/contracts/src/input-limits";
import { checkAgentParameters, checkAgentSql, schemaChange } from "../../../src/backend/agent-data/agent-database-rules";
import { handleDataTool } from "../../../src/backend/agent/data-tools";
import { profileAgentToolErrorMessage } from "../../../src/backend/agent/profile-tools";
import { codeBotToolResult } from "../../../src/backend/agent/routine-tools";
import { handleSidebarTool } from "../../../src/backend/agent/sidebar-tools";
import { runLocalSkillTool } from "../../../src/backend/agent/skill-tools";

const out = join(dirname(fileURLToPath(import.meta.url)), "..", "tests", "fixtures");
mkdirSync(out, { recursive: true });

function rng(seed: number) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const r = rng(20260101);
const pick = <T>(l: readonly T[]): T => l[Math.floor(r() * l.length)] as T;
const chance = (p: number) => r() < p;
const plain = (v: any) => (v === undefined ? null : JSON.parse(JSON.stringify(v)));
const redact = (value: string) => value.replace(/secret-\d+/g, "[redacted]");

// ---------------------------------------------------------------- SQL
const FRAGMENTS = [
  "select", "SELECT", "Select", "insert into t values", "update t set a = 1", "delete from t", "create table t (a)", "drop table t",
  "alter table t add b", "with c as (select 1)", "WITH c AS (SELECT 1) insert into t select * from c", "values (1)", "explain select 1",
  "explain query plan select 1", "pragma x", "attach 'f' as g", "detach g", "vacuum", "begin", "commit", "end", "rollback", "savepoint s",
  "release s", "analyze", "reindex", "replace into t values (1)", "create trigger tr after insert on t begin select 1; end",
  "create temp trigger x after insert on t begin update t set a = 1; select 2; end", "create temporary table z (a)", "'str''ing'",
  '"id"', "`bt`", "[br]", "x'AB'", "X'ff'", "-- comment\n", "-- tail", "/* block */", "/* unterminated", "'unterminated", '"open', "[open",
  "?", "?1", "?2", "(?)", "(?, ?)", ":named", "@at", "$dollar", ";", " ; ", "\n", "  ", "\t", "(", "(select 1)", ")", "))", "a", "b", "t",
  "1", "日本語", "über", "emoji😀", "where", "from", "values", "order by", "limit ?", "select ?, ?", "select 1;", "select 1; select 2",
  "select 1;;", "select 1; -- c", "select 1 /* c */ ;", " ", " ", "﻿", "x", "X", "'", '"', "*", "=", ",",
];
const CLEAN = [
  "SELECT * FROM t", "select a, b from t where a = ? and b = ?", "INSERT INTO t (a, b) VALUES (?, ?)", "INSERT INTO t (a) VALUES (?), (?), (?)",
  "UPDATE t SET a = ? WHERE id = ?", "DELETE FROM t WHERE id = ?", "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT)",
  "DROP TABLE people", "ALTER TABLE people ADD COLUMN age INTEGER", "WITH x AS (SELECT 1) SELECT * FROM x",
  "WITH x AS (SELECT ? AS v) INSERT INTO t SELECT v FROM x", "EXPLAIN SELECT 1", "VALUES (1), (2)", "select 'a;b', \"c;d\" from t",
  "select 1 -- why?\n", "select /* ? */ ?", "select [a b] from t", "select x'00' ", "SELECT 'it''s' , ?",
  "CREATE TRIGGER trg AFTER INSERT ON t BEGIN UPDATE t SET a = 1; END", "PRAGMA table_info(t)", "  \n\t ", "",
];
function sqlText(): string {
  if (chance(0.45)) return pick(CLEAN);
  const parts = Array.from({ length: 1 + Math.floor(r() * 8) }, () => pick(FRAGMENTS));
  return parts.join(chance(0.7) ? " " : "");
}
function paramValue(): any {
  return pick([null, true, false, 0, 1, -1, 3.5, 1e21, "a", "", "text", "日本語", "😀", "x".repeat(40), {}, [], { a: 1 }, [1]]);
}
function paramsFor(sql: string): any {
  const roll = r();
  if (roll < 0.06) return undefined;
  if (roll < 0.1) return null;
  if (roll < 0.14) return pick(["x", 5, {}, true]);
  const marks = (sql.match(/\?/g) ?? []).length;
  const length = roll < 0.9 ? marks : Math.max(0, marks + pick([-1, 1, 2, 100, 101]));
  return Array.from({ length }, () => (chance(0.93) ? pick([null, true, false, 0, 1, -1, 3.5, "a", "", "text", "日本語", "😀"]) : paramValue()));
}

const rules: any[] = [];
for (let i = 0; i < 1800; i++) {
  const sql = sqlText();
  const params = paramsFor(sql);
  rules.push({
    sql,
    ...(params === undefined ? {} : { params }),
    read: plain(checkAgentSql(sql, "read")),
    write: plain(checkAgentSql(sql, "write")),
    change: plain(schemaChange(sql)),
    parameters: plain(checkAgentParameters(params, sql)),
  });
}
// a few long ones
for (const sql of ["select " + "1,".repeat(9_999) + "1", "select " + "1,".repeat(10_000) + "1", "x".repeat(20_000), "x".repeat(20_001), " ".repeat(30_000)]) {
  rules.push({ sql, read: plain(checkAgentSql(sql, "read")), write: plain(checkAgentSql(sql, "write")), change: plain(schemaChange(sql)), parameters: plain(checkAgentParameters(undefined, sql)) });
}

// ---------------------------------------------------------------- argument fuzzing
const BAD = [null, true, false, 0, 1, -1, 1.5, 2 ** 53, -(2 ** 53), 1e300, -1e300, [], {}, [1, "a"], { a: 1 }, "", " ", "x"];
const unicode = (n: number) => "😀".repeat(n);
function stringPool(max: number): any[] {
  return ["", " ", "a", "  padded  ", "x".repeat(max), "x".repeat(max + 1), "y".repeat(max - 1), unicode(Math.floor(max / 2)), unicode(max), unicode(max + 1), "\t tabbed \n", "日本語", "secret-12", ...BAD];
}
function fuzz(valid: Record<string, any>, pools: Record<string, any[]>): any {
  const roll = r();
  if (roll < 0.03) return pick([null, "x", [], 5, true]);
  const args: Record<string, any> = {};
  for (const [key, value] of Object.entries(valid)) {
    if (chance(0.72)) args[key] = value;
    else if (chance(0.3)) continue;
    else args[key] = pick(pools[key] ?? BAD);
  }
  if (chance(0.12)) args[pick(["extra", "name2", "__proto__x", "a.b", "has space"])] = pick(BAD);
  if (chance(0.03)) args[pick(["extra", "other"])] = 1;
  return args;
}
const hex = () => Array.from({ length: 36 }, () => pick("0123456789abcdef-".split(""))).join("");
const skillId = () => `local-skill-${hex()}`;

// ---------------------------------------------------------------- error shapes
function describeError(tool: string, failure: any) {
  const cause = failure?.cause ?? failure;
  if (cause instanceof z.ZodError) {
    return {
      zod: true,
      issues: plain(cause.issues),
      message: cause.message,
      agentMessage: profileAgentToolErrorMessage(tool, cause),
    };
  }
  return { zod: false, message: cause instanceof Error ? cause.message : String(cause) };
}
async function run(tool: string, effect: Effect.Effect<any, any>) {
  const result = await Effect.runPromise(Effect.result(effect as never));
  if (Result.isFailure(result as never)) return { threw: describeError(tool, (result as any).failure) };
  return { ret: plain((result as any).success) };
}

// ---------------------------------------------------------------- data tools
const DATA_TOOLS = ["list_tables", "query_data", "execute_data", "delete_table"];
const data: any[] = [];
for (let i = 0; i < 900; i++) {
  const tool = pick(DATA_TOOLS);
  const sql = chance(0.8) ? pick(CLEAN.slice(0, 20)) : sqlText();
  let args: any;
  if (tool === "list_tables") args = chance(0.8) ? {} : fuzz({}, {});
  else if (tool === "delete_table") args = fuzz({ name: "people" }, { name: stringPool(INPUT_LIMITS.sharedTableName) });
  else {
    const params = paramsFor(sql);
    args = fuzz({ sql, ...(params === undefined ? {} : { params }) }, { sql: [...stringPool(20_000).filter((s) => typeof s !== "string" || s.length < 100), sqlText()], params: [null, "x", 5, {}, [{}], [[1]], [1, "a", null, true], ...BAD] });
  }
  const available = !chance(0.05);
  const script = {
    list: pick([{ ok: true, value: [{ name: "people", ownerAgentId: "a1", rowCount: 3, sql: "CREATE TABLE people (id)" }, { name: "x", ownerAgentId: null, rowCount: null, sql: "" }] }, { ok: true, value: [] }, { ok: false, message: "No shared data yet." }, "throw"]),
    query: pick([{ ok: true, value: { columns: ["a", "b"], rows: [[1, "x"], [2, null]], truncated: false } }, { ok: true, value: { columns: ["a"], rows: [[1]], truncated: true } }, { ok: false, message: "no such table: t" }, "throw"]),
    execute: pick([{ ok: true, value: { changes: 2, lastInsertRowid: 7 } }, { ok: false, message: "You can drop only your own tables." }, "throw"]),
    remove: pick([{ ok: true, value: "people" }, { ok: false, message: "No such table." }, "throw"]),
  } as any;
  const calls: any[] = [];
  const reply = (name: string, args: any[]) => {
    calls.push({ m: name, args: plain(args) });
    const entry = script[name];
    return entry === "throw" ? Effect.fail(new Error(`scripted ${name} failure`)) : Effect.succeed(entry);
  };
  const tables = available
    ? ({
        list: () => reply("list", []),
        query: (...a: any[]) => reply("query", a),
        execute: (...a: any[]) => reply("execute", a),
        remove: (...a: any[]) => reply("remove", a),
      } as never)
    : null;
  const outcome = await run(tool, handleDataTool(tool, args, "agent-1", tables) as never);
  data.push({ tool, args: plain(args), available, script, calls, ...outcome });
}
// not a data tool
data.push({ tool: "send_message", args: {}, available: true, script: {}, calls: [], ret: null });

// ---------------------------------------------------------------- sidebar tools
const SIDEBAR = ["list_sections", "create_section", "rename_section", "delete_section", "assign_agent_section"];
const sidebar: any[] = [];
for (let i = 0; i < 700; i++) {
  const tool = pick(SIDEBAR);
  const section = pick(["s1", "s2", "missing", "x".repeat(128)]);
  const valid: Record<string, any> = {
    list_sections: {},
    create_section: { name: pick(["Work", "  Trim me  ", "x".repeat(40)]) },
    rename_section: { sectionId: section, name: pick(["New", " Spaced "]) },
    delete_section: { sectionId: section },
    assign_agent_section: { agentId: pick(["a1", "a2", "ch1", "nobody"]), sectionId: pick([section, null]) },
  }[tool]!;
  const args = tool === "list_sections" && chance(0.7) ? {} : fuzz(valid, { name: stringPool(40), sectionId: [...stringPool(128), null], agentId: stringPool(128) });
  const hasSidebar = !chance(0.05);
  const layout = { sections: [{ id: "s1", name: "One" }, { id: "s2", name: "Two" }], assignments: { a1: "s1" } };
  const mutateScript = pick([{ ok: layout }, { ok: { ...layout, sections: [layout.sections[0]] } }, { fail: "That section name is already used." }, { fail: "secret-9 leaked" }]) as any;
  const calls: any[] = [];
  const store = hasSidebar
    ? ({
        getSnapshot: () => (calls.push({ m: "getSnapshot" }), layout),
        mutate: (action: any, known: ReadonlySet<string>) => {
          calls.push({ m: "mutate", action: plain(action), known: [...known].sort() });
          return mutateScript.fail ? Effect.fail({ cause: new Error(mutateScript.fail) }) : Effect.succeed(mutateScript.ok);
        },
      } as never)
    : null;
  const agents = new Set(["a1", "a2"]);
  const channels = new Set(["ch1"]);
  const outcome = await run(tool, handleSidebarTool(tool, args, store, () => agents, () => channels) as never);
  sidebar.push({ tool, args: plain(args), hasSidebar, layout, mutateScript, calls, ...outcome });
}
sidebar.push({ tool: "send_message", args: {}, hasSidebar: true, layout: { sections: [] }, mutateScript: { ok: {} }, calls: [], ret: null });

// ---------------------------------------------------------------- skill tools
const SKILL_TOOLS = ["create_skill", "revise_skill", "list_local_skills", "read_local_skill", "install_local_skill", "set_skill_enabled", "uninstall_skill"];
const skills: any[] = [];
const detail = (n: number) => ({ id: skillId(), slug: `skill-${n}`, name: `Skill ${n}`, description: "d", version: n + 1, updatedAt: "2026-01-01T00:00:00.000Z", files: [{ path: "SKILL.md", size: 10 }], instructions: "Do it. secret-5", ...(chance(0.5) ? { examplePrompt: pick(["Try it", "", null]) } : {}), archivePath: "/tmp/a.zip" });
for (let i = 0; i < 700; i++) {
  const tool = pick(SKILL_TOOLS);
  const id = skillId();
  const valid: Record<string, any> = {
    create_skill: { sourcePath: pick(["skills/mine", "x".repeat(4096)]) },
    revise_skill: { skillId: id, expectedRevision: pick([1, 2, 9]), sourcePath: "skills/mine" },
    list_local_skills: {},
    read_local_skill: { skillId: id, ...(chance(0.5) ? { revision: pick([1, 3]) } : {}) },
    install_local_skill: { ...(chance(0.5) ? { agentId: pick(["a1", " a2 ", "ghost"]) } : {}), skillId: id, revision: pick([1, 4]) },
    set_skill_enabled: { ...(chance(0.5) ? { agentId: pick(["a1", "ghost"]) } : {}), skillId: pick([id, "github-skill", "x".repeat(256)]), enabled: pick([true, false]) },
    uninstall_skill: { ...(chance(0.5) ? { agentId: pick(["a1", "ghost"]) } : {}), skillId: pick([id, "installed-1", "workspace-1"]) },
  }[tool]!;
  const args = tool === "list_local_skills" && chance(0.7) ? {} : fuzz(valid, { sourcePath: stringPool(4096), skillId: [...stringPool(256), id, `local-skill-${hex().toUpperCase()}`, "local-skill-x"], expectedRevision: BAD, revision: BAD, agentId: stringPool(128), enabled: BAD });
  const script = {
    detail: detail(i),
    listed: pick([[], [detail(1), detail(2)]]),
    unreadable: pick([[], [{ skillId: "local-skill-bad", error: "unreadable" }]]),
    installed: pick([[{ skillId: "installed-1", origin: "library", name: "I1", installedVersion: 2 }], [{ skillId: "workspace-1", origin: "workspace", name: "W" }], []]),
    installedSkill: { skillId: "installed-1", installedVersion: 3, name: "Installed One", enabled: true },
    fail: pick([null, null, null, null, "That skill was changed. Read it again.", "secret-77 failed"]),
    failTarget: chance(0.1),
    failEvent: chance(0.05),
    available: !chance(0.04),
  };
  const calls: any[] = [];
  const events: any[] = [];
  const failure = () => (script.fail ? Effect.fail({ _tag: "ToolOperationFailed", cause: new Error(script.fail) }) : null);
  const answer = (name: string, input: any, value: any) => {
    calls.push({ m: name, args: plain(input) });
    return failure() ?? Effect.succeed(value);
  };
  const api = {
    create: (input: any) => answer("create", input, script.detail),
    revise: (input: any) => answer("revise", input, script.detail),
    list: () => answer("list", [], { skills: script.listed, unreadable: script.unreadable }),
    get: (input: any) => answer("get", input, script.detail),
    install: (input: any) => answer("install", input, script.installedSkill),
    listInstalled: (agentId: string) => answer("listInstalled", agentId, script.installed),
    setEnabled: (input: any) => answer("setEnabled", input, script.installedSkill),
    uninstall: (input: any) => answer("uninstall", input, undefined),
  } as never;
  const targetAgent = (agentId: string | undefined) => {
    calls.push({ m: "targetAgent", args: plain([agentId ?? null]) });
    if (script.failTarget || agentId === "ghost") throw new Error("Unknown agent.");
    return agentId ?? "agent-1";
  };
  const onChanged = (event: any) => {
    events.push(plain(event));
    if (script.failEvent) throw new Error("secret-3 could not be saved");
  };
  // the router's wrapper (`#handleCodeBotTool`): success is `codeBotToolResult` with redacted text, any failure is a redacted failure report
  const thrown = (value: any) => ({ success: false, contentItems: [{ type: "inputText", text: redact(value instanceof Error ? value.message : String(value)) }] });
  const answerValue: any = await Effect.runPromise(
    Effect.gen(function* () {
      if (!script.available) throw new Error("Local skill tools are unavailable.");
      const value = codeBotToolResult(yield* runLocalSkillTool(api, "agent-1", tool, args, (agentId) => targetAgent(agentId), onChanged) as never);
      return { ...value, contentItems: value.contentItems.map((item: any) => ({ ...item, text: redact(item.text) })) };
    }).pipe(
      Effect.catch((failure: any) => Effect.succeed(thrown(failure.cause))),
      Effect.catchDefect((defect: any) => Effect.succeed(thrown(defect))),
    ) as never,
  );
  skills.push({ tool, args: plain(args), script, calls, events, answer: plain(answerValue) });
}

writeFileSync(join(out, "tools.json"), JSON.stringify({ rules, data, sidebar, skills }));
console.log(`tools.json: ${rules.length} rule cases, ${data.length} data, ${sidebar.length} sidebar, ${skills.length} skill steps`);
