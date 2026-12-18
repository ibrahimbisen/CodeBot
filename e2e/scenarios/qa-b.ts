// QA-E2E-B scenarios (owner QA-E2E-B, 69bec9a41:docs/rust-migration/status/e2e.md "QA-E2E-B"): the groups whose owners report
// "done", called on `window.codebot` in one page step each, normalized like `ports.ts`, and compared with the
// Electron flags-off run. Not in `TAURI_SCENARIOS` (QA-E2E's loop); run with
// `e2e/run.sh --tauri-only --tauri-mode app --run-id qbN --tauri-scenarios qab-...`.
// An argument string "$u8:<base64>" becomes a `Uint8Array` in the page (the `$bytes` shim of the Tauri page);
// "$ref:<step>.<path>" is an earlier answer.
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { request as httpRequest } from "node:http";
import { dirname, join, sep } from "node:path";
import {
  type Json,
  NOT_IMPLEMENTED_IN_SHELL,
  type Outcome,
  type Scenario,
  type ScenarioContext,
  type ScenarioReturn,
} from "../harness/scenario";
import { type AccountMock, startAccountMock } from "../mocks/account";
import { NOT_READY, notReadyChannel } from "./ports";

const STEP_MS = 20_000;
const EVENT_MS = 1_500;
const LOAD_MS = 30_000;
const UUID = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/giu;
const ISO_TIME = /\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?/gu;
const LOOPBACK_PORT = /\b(127\.0\.0\.1|localhost|\[::1\]):\d{2,5}\b/gu;

interface Step {
  key: string;
  path: string;
  args?: Json[];
  event?: string;
}

interface StepResult {
  value?: Json;
  error?: string;
  events?: Json[];
  missing?: boolean;
}

interface Area {
  id: string;
  title: string;
  steps: (context: ScenarioContext) => Step[];
  /** Node-side checks after the page steps (the Team API over loopback). */
  after?: (context: ScenarioContext, results: Record<string, StepResult>) => Promise<Outcome>;
}

async function runSteps(context: ScenarioContext, steps: Step[]): Promise<Record<string, StepResult>> {
  const text = await context.page.evaluate(
    async ({ stepsJson, stepMs, eventMs, loadMs }) => {
      const loadStart = performance.now();
      while (document.readyState !== "complete" && performance.now() - loadStart < loadMs)
        await new Promise((done) => setTimeout(done, 100));
      await new Promise((done) => setTimeout(done, 250));
      type Value = string | number | boolean | null | Value[] | { [key: string]: Value };
      const list: { key: string; path: string; args?: Value[]; event?: string; pauseMs?: number }[] =
        JSON.parse(stepsJson);
      const results: Record<string, { value?: Value; error?: string; events?: Value[]; missing?: boolean }> = {};
      // No named helpers here: tsx wraps them in `__name`, which the page does not have.
      for (const step of list) {
        if (step.pauseMs) await new Promise((done) => setTimeout(done, step.pauseMs));
        let owner: object = window;
        let target: unknown = window.codebot;
        for (const part of step.path.split(".")) {
          if (typeof target !== "object" || target === null) break;
          owner = target;
          target = Object.entries(target).find(([name]) => name === part)?.[1];
        }
        if (typeof target !== "function") {
          results[step.key] = { missing: true };
          continue;
        }
        const events: Value[] = [];
        let stop: unknown = null;
        if (step.event) {
          let eventOwner: object = window;
          let subscribe: unknown = window.codebot;
          for (const part of step.event.split(".")) {
            if (typeof subscribe !== "object" || subscribe === null) break;
            eventOwner = subscribe;
            subscribe = Object.entries(subscribe).find(([name]) => name === part)?.[1];
          }
          if (typeof subscribe === "function")
            stop = subscribe.call(eventOwner, (payload: unknown) =>
              events.push(
                JSON.parse(
                  JSON.stringify(payload ?? null, (_key: string, item: unknown) =>
                    item instanceof Uint8Array ? { $u8Length: item.length } : item,
                  ) ?? "null",
                ),
              ),
            );
        }
        const args: unknown[] = JSON.parse(JSON.stringify(step.args ?? []), (_name: string, value: Value) => {
          if (typeof value !== "string") return value;
          if (value.startsWith("$u8:")) return Uint8Array.from(atob(value.slice(4)), (c) => c.charCodeAt(0));
          if (!value.startsWith("$ref:")) return value;
          const [key = "", ...path] = value.slice(5).split(".");
          let found: Value | undefined = results[key]?.value;
          for (const part of path)
            found = Array.isArray(found)
              ? found[Number(part)]
              : typeof found === "object" && found !== null
                ? found[part]
                : undefined;
          return found ?? null;
        });
        const entry: { value?: Value; error?: string; events?: Value[] } = {};
        let timer: ReturnType<typeof setTimeout> | undefined;
        const late = new Promise<never>((_, reject) => {
          timer = setTimeout(() => reject(new Error(`no answer within ${stepMs} ms`)), stepMs);
        });
        try {
          const answer = await Promise.race([Promise.resolve(target.apply(owner, args)), late]);
          entry.value = JSON.parse(
            JSON.stringify(answer ?? null, (_key: string, item: unknown) =>
              item instanceof Uint8Array ? { $u8Length: item.length } : item,
            ) ?? "null",
          );
        } catch (error) {
          entry.error = error instanceof Error ? error.message : String(error);
        } finally {
          clearTimeout(timer);
        }
        if (step.event) {
          const end = performance.now() + eventMs;
          while (events.length === 0 && performance.now() < end) await new Promise((done) => setTimeout(done, 50));
          entry.events = events.slice();
          if (typeof stop === "function") stop();
        }
        results[step.key] = entry;
      }
      return JSON.stringify(results);
    },
    { stepsJson: JSON.stringify(steps), stepMs: STEP_MS, eventMs: EVENT_MS, loadMs: LOAD_MS },
  );
  return JSON.parse(text);
}

function commonFolder(left: string, right: string): string | null {
  const a = left.split(sep);
  const b = right.split(sep);
  let length = 0;
  while (length < a.length && length < b.length && a[length] === b[length]) length += 1;
  const folder = a.slice(0, length).join(sep);
  return folder.split(sep).length > 3 ? folder : null;
}

function placeholders(context: ScenarioContext): [string, string][] {
  const pairs: [string, string][] = [];
  const add = (path: string | null | undefined, name: string) => {
    if (!path) return;
    pairs.push([path, name]);
    if (path.startsWith("/var/")) pairs.push([`/private${path}`, name]);
    if (path.startsWith("/private/var/")) pairs.push([path.slice("/private".length), name]);
  };
  const profile = context.app.options.profileDir;
  add(profile, "<user-data>");
  add(context.workspace, "<workspace>");
  add(context.env.HOME, "<home>");
  add(context.env.PATH?.split(":")[0], "<bin>");
  add(commonFolder(profile, context.workspace) ?? dirname(context.workspace), "<root>");
  return pairs.sort((left, right) => right[0].length - left[0].length);
}

/**
 * A download that the run refuses on purpose. Electron's blocked request says "Request was cancelled.", the Tauri
 * shell's egress proxy says "connect ECONNRESET host:port", and a Tauri run whose `.downloads` folder is a file (the
 * harness plants it, `tauri-session.ts`) says "EEXIST ..." which the status shows as "Download failed. Try again.".
 * The wording is the sandbox's, not the product's, so it is compared as one text. `Error[ref]:` is the reference id
 * that Electron's IPC wrapper adds to an error that the Tauri shell has no id for; it is dropped from both.
 */
const REFUSED_DOWNLOAD =
  /CodeBot could not download \S+?\. (?:Request was cancelled\.|connect ECONNRESET \S+|EEXIST[^\n]*)|Download failed\. Try again\./gu;

function cleanText(text: string, pairs: [string, string][]): string {
  let out = text;
  for (const [from, to] of pairs) out = out.split(from).join(to);
  return out
    .replace(UUID, "<uuid>")
    .replace(ISO_TIME, "<time>")
    .replace(LOOPBACK_PORT, "$1:<port>")
    .replace(REFUSED_DOWNLOAD, "<download refused>")
    .replace(/\bError\[ref\]:/gu, "Error:");
}

function isTime(value: number): boolean {
  return (
    Number.isInteger(value) &&
    ((value > 1_500_000_000_000 && value < 2_500_000_000_000) || (value > 1_500_000_000 && value < 2_500_000_000))
  );
}

function normalize(value: Json, pairs: [string, string][]): Json {
  if (typeof value === "string") return cleanText(value, pairs);
  if (typeof value === "number") return isTime(value) ? "<time>" : value;
  if (Array.isArray(value)) return value.map((entry) => normalize(entry, pairs));
  if (value === null || typeof value !== "object") return value;
  const out: { [key: string]: Json } = {};
  for (const key of Object.keys(value).sort()) {
    const entry = value[key];
    if (entry !== undefined) out[cleanText(key, pairs)] = normalize(entry, pairs);
  }
  return out;
}

function outcomeOf(result: StepResult | undefined, pairs: [string, string][]): Json {
  if (!result) return "<no result>";
  if (result.missing) return "<no method>";
  if (result.error !== undefined) {
    const missing = NOT_IMPLEMENTED_IN_SHELL.exec(result.error);
    if (missing) return `${NOT_READY}${missing[1]}>`;
    const text = result.error
      .replace(/^Error invoking remote method '[^']+': /u, "")
      .replace(/\[ref:[^\]]+\]/gu, "[ref]");
    return { error: cleanText(text, pairs) };
  }
  const out: { [key: string]: Json } = { value: normalize(result.value ?? null, pairs) };
  if (result.events) out.events = normalize(result.events, pairs);
  return out;
}

function scenario(area: Area): Scenario {
  return {
    id: area.id,
    phase: "first",
    title: area.title,
    async run(context): Promise<ScenarioReturn> {
      const steps = area.steps(context);
      const results = await runSteps(context, steps);
      const pairs = placeholders(context);
      const outcome: Outcome = {};
      const notReady = new Set<string>();
      for (const step of steps) {
        const value = outcomeOf(results[step.key], pairs);
        const channel = notReadyChannel(value);
        if (channel) notReady.add(channel);
        outcome[step.key] = value;
      }
      if (area.after) Object.assign(outcome, await area.after(context, results));
      return { outcome, evidence: { steps: steps.length, notReady: [...notReady] } };
    },
  };
}

const ref = (path: string) => `$ref:${path}`;

/** 0.5 s of silence, 16 kHz mono 16-bit PCM in a WAV header. */
function silentWav(): string {
  const samples = 8000;
  const data = samples * 2;
  const wav = Buffer.alloc(44 + data);
  wav.write("RIFF", 0);
  wav.writeUInt32LE(36 + data, 4);
  wav.write("WAVEfmt ", 8);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(16_000, 24);
  wav.writeUInt32LE(32_000, 28);
  wav.writeUInt16LE(2, 32);
  wav.writeUInt16LE(16, 34);
  wav.write("data", 36);
  wav.writeUInt32LE(data, 40);
  return `$u8:${wav.toString("base64")}`;
}

const TEST_KEY = "sk-qa-e2e-b-test-key-0000000000000000";
const CUSTOM = {
  id: "qab-endpoint",
  name: "QA-B endpoint",
  baseUrl: "http://127.0.0.1:9/v1",
  apiKey: "sk-qa-e2e-b-custom-0000000000000000",
  models: [{ id: "qab-model", name: "QA-B model" }],
  headers: [],
};

const PROVIDER_ADMIN: Area = {
  id: "qab-provider-admin",
  title:
    "Provider admin: runtimes (start-up download, update check, download and cancel), API key set/clear, custom endpoints",
  steps: () => [
    { key: "runtimes", path: "providerAdmin.getRuntimes" },
    { key: "updates", path: "providerAdmin.checkRuntimeUpdates" },
    { key: "download", path: "providerAdmin.downloadRuntime", args: ["grok"] },
    { key: "cancel", path: "providerAdmin.cancelRuntime", args: ["grok"] },
    { key: "keyBefore", path: "providerAdmin.getApiKeyState", args: ["deepseek"] },
    { key: "keySet", path: "providerAdmin.setApiKey", args: [{ provider: "deepseek", key: TEST_KEY }] },
    { key: "keyAfterSet", path: "providerAdmin.getApiKeyState", args: ["deepseek"] },
    { key: "keyClear", path: "providerAdmin.clearApiKey", args: ["deepseek"] },
    { key: "keyAfterClear", path: "providerAdmin.getApiKeyState", args: ["deepseek"] },
    { key: "keyBad", path: "providerAdmin.setApiKey", args: [{ provider: "deepseek", key: "a\u0007b" }] },
    { key: "customSave", path: "customProviders.save", args: [CUSTOM] },
    { key: "customList", path: "customProviders.list" },
    { key: "customScopedList", path: "providerAdmin.listCustomProviders" },
    {
      key: "customUpdate",
      path: "customProviders.update",
      args: [{ ...CUSTOM, name: "QA-B endpoint renamed", apiKey: null }],
    },
    { key: "customListAfterUpdate", path: "customProviders.list" },
    { key: "customDelete", path: "customProviders.delete", args: [{ id: CUSTOM.id }] },
    { key: "customListAfterDelete", path: "customProviders.list" },
    { key: "customBad", path: "customProviders.save", args: [{ ...CUSTOM, baseUrl: "not a url" }] },
    { key: "status", path: "providerRuntimes.getStatus", pauseMs: 3000 },
    { key: "agentStatus", path: "agent.getStatus" },
  ],
  // Only the Hermes provider of the agent status (the input of the runtime snapshot's `hermes` row).
  after: async (_context, results): Promise<Outcome> => {
    const status = results.agentStatus?.value;
    const providers =
      status && typeof status === "object" && !Array.isArray(status) && Array.isArray(status.providers)
        ? status.providers
        : [];
    const hermes = providers.find(
      (row) => row !== null && typeof row === "object" && !Array.isArray(row) && row.id === "hermes",
    );
    const row = hermes && typeof hermes === "object" && !Array.isArray(hermes) ? hermes : null;
    return {
      agentStatus: results.agentStatus?.error
        ? { error: results.agentStatus.error }
        : { hermes: row ? { state: row.state ?? null, off: row.off ?? null } : "<absent>" },
    };
  },
};

const HOST_ADMIN: Area = {
  id: "qab-host-admin",
  title: "Host admin (local): every read, timezone and turn limits changed and restored, bad values",
  steps: () => [
    { key: "release", path: "hostAdmin.getReleaseStatus" },
    { key: "update", path: "hostAdmin.getUpdateStatus" },
    { key: "advanced", path: "hostAdmin.getAdvancedFeatures" },
    { key: "browserSwitch", path: "hostAdmin.getBrowserSwitch" },
    { key: "tabLimit", path: "hostAdmin.getBrowserTabLimit" },
    { key: "timezone", path: "hostAdmin.getTimezone" },
    { key: "signalHome", path: "hostAdmin.getSignalHome" },
    { key: "voiceModel", path: "hostAdmin.getVoiceModel" },
    { key: "turnLimits", path: "hostAdmin.getTurnLimits" },
    { key: "personality", path: "hostAdmin.getPersonality" },
    { key: "memoryLimit", path: "hostAdmin.getAgentMemoryLimit" },
    { key: "memoryReview", path: "hostAdmin.getMemoryReview" },
    { key: "skillLearning", path: "hostAdmin.getSkillLearning" },
    { key: "browsingMemory", path: "hostAdmin.getBrowsingMemory" },
    { key: "machineAlerts", path: "hostAdmin.getMachineAlerts" },
    { key: "promptCacheTtl", path: "hostAdmin.getPromptCacheTtl" },
    { key: "cacheCompaction", path: "hostAdmin.getCacheExpiryCompaction" },
    { key: "claudeUserSetup", path: "hostAdmin.getClaudeUserSetup" },
    { key: "claudeChrome", path: "hostAdmin.getClaudeChrome" },
    { key: "claudeCompact", path: "hostAdmin.getClaudeCompactWindow" },
    { key: "providerEnv", path: "hostAdmin.getProviderEnvironment", args: ["claude"] },
    { key: "modelVisibility", path: "hostAdmin.getModelVisibility", args: [{ provider: "codex" }] },
    { key: "agentAccess", path: "hostAdmin.getAgentAccess" },
    { key: "auditLog", path: "hostAdmin.getAuditLog" },
    { key: "timezoneSet", path: "hostAdmin.setTimezone", args: ["Europe/Berlin"] },
    { key: "timezoneRead", path: "hostAdmin.getTimezone" },
    { key: "timezoneBad", path: "hostAdmin.setTimezone", args: ["Mars/Base"] },
    { key: "timezoneRestore", path: "hostAdmin.setTimezone", args: [null] },
    { key: "limitsSet", path: "hostAdmin.setTurnLimits", args: [{ turnLimit: 7, agentTaskLimit: 3 }] },
    { key: "limitsRead", path: "hostAdmin.getTurnLimits" },
    { key: "limitsBad", path: "hostAdmin.setTurnLimits", args: [{ turnLimit: -1, agentTaskLimit: null }] },
    { key: "limitsRestore", path: "hostAdmin.setTurnLimits", args: [{ turnLimit: null, agentTaskLimit: null }] },
  ],
};

function httpGet(url: string, headers: Record<string, string>): Promise<string> {
  return new Promise((resolve) => {
    const request = httpRequest(new URL(url), { method: "GET", headers, timeout: 10_000 }, (response) => {
      let body = "";
      response.setEncoding("utf8");
      response.on("data", (chunk: string) => {
        body += chunk;
      });
      response.on("end", () => {
        let keys = "";
        try {
          const parsed = JSON.parse(body);
          if (parsed && typeof parsed === "object") keys = Object.keys(parsed).sort().join(",");
        } catch {
          keys = "<not json>";
        }
        resolve(`${response.statusCode ?? 0} ${keys}`);
      });
    });
    request.on("timeout", () => request.destroy(new Error("timeout")));
    request.on("error", (error) => resolve(`-1 ${error.message}`));
    request.end();
  });
}

const HOST: Area = {
  id: "qab-host",
  title: "Host (this computer's Team server) and its events: status, configure, start, Team API over loopback, stop",
  steps: () => [
    { key: "statusBefore", path: "host.getStatus" },
    { key: "presence", path: "host.getPresence" },
    { key: "policy", path: "host.getRemoteControlPolicy" },
    { key: "lockedScreen", path: "host.getLockedScreenAccess" },
    { key: "configure", path: "host.configure", args: [{ serverName: "QA-B host" }], event: "host.event" },
    { key: "start", path: "host.start" },
    { key: "statusStarted", path: "host.getStatus" },
    { key: "members", path: "host.listMembers" },
    { key: "invites", path: "host.listInvites" },
    { key: "sessions", path: "host.listSessions" },
    { key: "eventsStatus", path: "events.getStatus" },
    { key: "routines", path: "events.listRoutines", args: [{ owner: { kind: "agent", id: "agent-none" } }] },
    {
      key: "activity",
      path: "events.listActivity",
      args: [{ owner: { kind: "agent", id: "agent-none" }, routineId: "none" }],
    },
  ],
  after: async (_context, results): Promise<Outcome> => {
    const status = results.statusStarted?.value;
    const apiUrl =
      status && typeof status === "object" && !Array.isArray(status) && typeof status.apiUrl === "string"
        ? status.apiUrl
        : null;
    if (!apiUrl) return { teamApi: "no apiUrl" };
    const protocol = { "x-codebot-team-protocol": "10" };
    return {
      teamApiLoopback: /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])(:|\/)/u.test(apiUrl),
      teamApiCompatibility: await httpGet(new URL("/v1/compatibility", apiUrl).toString(), protocol),
      teamApiCompatibilityV1: await httpGet(new URL("/v1/compatibility", apiUrl).toString(), {}),
      teamApiMe: await httpGet(new URL("/v1/me", apiUrl).toString(), protocol),
    };
  },
};

const SERVERS: Area = {
  id: "qab-servers",
  title: "Servers: list, select local, mute and hide (restored), notification level, presence of local, bad joins",
  steps: () => [
    { key: "list", path: "servers.list" },
    { key: "select", path: "servers.select", args: ["local"] },
    { key: "muteOn", path: "servers.setMuted", args: [{ serverId: "local", muted: true }] },
    { key: "listMuted", path: "servers.list" },
    { key: "muteOff", path: "servers.setMuted", args: [{ serverId: "local", muted: false }] },
    { key: "level", path: "servers.setNotificationLevel", args: [{ serverId: "local", level: "needs-me" }] },
    { key: "levelRestore", path: "servers.setNotificationLevel", args: [{ serverId: "local", level: "all" }] },
    { key: "presenceFor", path: "servers.getPresenceFor", args: ["local"] },
    { key: "presence", path: "servers.getPresence" },
    { key: "directThreads", path: "servers.listDirectThreads" },
    { key: "removeLocal", path: "servers.remove", args: ["local"] },
    { key: "retryUnknown", path: "servers.retryConnection", args: ["server-unknown"] },
    { key: "previewHttp", path: "servers.previewInvite", args: [{ inviteUrl: "http://127.0.0.1:9/invite/abc" }] },
  ],
};

const VOICE: Area = {
  id: "qab-voice",
  title: "Voice: transcribe with audio bytes (the $bytes shim) and with no audio, streams, speech, server probe",
  steps: () => [
    { key: "settings", path: "voice.getSettings" },
    { key: "transcribe", path: "voice.transcribe", args: [{ audio: silentWav() }] },
    { key: "transcribeEmpty", path: "voice.transcribe", args: [{ audio: "$u8:" }] },
    { key: "transcribeBad", path: "voice.transcribe", args: [{ audio: "not bytes" }] },
    { key: "streamStart", path: "voice.startStream" },
    { key: "streamCancel", path: "voice.cancelStream", args: [{ streamId: ref("streamStart.streamId") }] },
    { key: "speechSettings", path: "voice.getSpeechSettings" },
    { key: "speak", path: "voice.speak", args: [{ text: "QA B", language: null }] },
    { key: "server", path: "voice.getServer" },
    { key: "probe", path: "voice.probeServer", args: [{ address: "http://127.0.0.1:9", apiKey: null }] },
  ],
};

const LIVE_PAGES: Area = {
  id: "qab-live-pages",
  title: "Live pages: list, preview of a missing page, close with nothing open, shares of a missing page",
  steps: (context) => [
    { key: "list", path: "livePages.list" },
    {
      key: "preview",
      path: "livePages.preview",
      args: [{ path: `${context.workspace}/missing-live-page.html`, fileId: "none", version: "1" }],
    },
    { key: "close", path: "livePages.close" },
    { key: "shares", path: "livePageShares.list", args: [{ path: `${context.workspace}/missing-live-page.html` }] },
    {
      key: "people",
      path: "livePageShares.people",
      args: [{ path: `${context.workspace}/missing-live-page.html`, query: "a" }],
    },
  ],
};

const VAULT: Area = {
  id: "qab-vault",
  title:
    "Vault and password managers (CONN): an API key saved, listed, revealed, deleted; bad saves; the manager lists",
  steps: () => [
    { key: "listBefore", path: "vault.list" },
    {
      key: "save",
      path: "vault.save",
      args: [{ kind: "apiKey", id: null, name: "QA-B key", notes: "e2e", key: "sk-qa-e2e-b-vault-00000000000000" }],
      event: "vault.changed",
    },
    { key: "reveal", path: "vault.reveal", args: [{ id: ref("save.items.0.id"), field: "key" }] },
    { key: "revealWrongField", path: "vault.reveal", args: [{ id: ref("save.items.0.id"), field: "password" }] },
    { key: "codes", path: "vault.codes" },
    { key: "hostList", path: "vault.hostList" },
    { key: "delete", path: "vault.delete", args: [ref("save.items.0.id")] },
    { key: "listAfter", path: "vault.list" },
    { key: "saveBad", path: "vault.save", args: [{ kind: "apiKey", id: null, name: "", notes: "", key: null }] },
    { key: "deleteUnknown", path: "vault.delete", args: ["vault-item-unknown"] },
    { key: "managers", path: "passwordManagers.list" },
    { key: "managersHost", path: "passwordManagers.hostList" },
  ],
};

/** Keeps only the keys of an answer whose numbers change from run to run (machine metrics, disk sizes). */
function keysOnly(result: StepResult | undefined): Json {
  if (!result) return "<no result>";
  if (result.error !== undefined) return { error: result.error };
  const value = result.value;
  return value && typeof value === "object" && !Array.isArray(value) ? Object.keys(value).sort() : typeof value;
}

const STORAGE: Area = {
  id: "qab-storage",
  title: "Storage and maintenance (CORE3-B): disk, machine metrics and load (keys only), removable runtimes, exports",
  steps: () => [
    { key: "disk", path: "storage.getDisk" },
    { key: "metrics", path: "storage.getMachineMetrics" },
    { key: "load", path: "storage.getMachineLoad" },
    { key: "removable", path: "storage.getRemovableRuntimes" },
    { key: "exportData", path: "maintenance.exportData" },
    { key: "exportDiagnostics", path: "maintenance.exportDiagnostics" },
  ],
  after: async (context, results): Promise<Outcome> => ({
    disk: keysOnly(results.disk),
    metrics: keysOnly(results.metrics),
    load: keysOnly(results.load),
    savedFiles: savedFiles(context.env.CODEBOT_SHELL_TEST_SAVE_DIR),
  }),
};

/** The files the test save dialog wrote (both apps: `CODEBOT_SHELL_TEST_SAVE_DIR/<name>`), by shape: the name with its
 * digits as N, empty or not, and the first bytes as a kind. */
function savedFiles(dir: string | undefined): Json {
  if (!dir) return "<no test save folder>";
  if (!existsSync(dir)) return "<test save folder missing>";
  return readdirSync(dir)
    .sort()
    .map((name) => {
      const path = join(dir, name);
      const size = statSync(path).size;
      const head = size > 0 ? readFileSync(path).subarray(0, 4) : Buffer.alloc(0);
      const kind =
        head[0] === 0x50 && head[1] === 0x4b ? "zip" : head[0] === 0x7b ? "json" : head.length ? "other" : "empty";
      return { name: name.replace(/\d+/gu, "N"), empty: size === 0, kind };
    });
}

const CLIENT_B: Area = {
  id: "qab-client-b",
  title: "Provider detection, local model servers, ACP registry (CLIENT-B): settings, lists, a loopback test",
  steps: () => [
    { key: "detection", path: "providerDetection.getSettings" },
    { key: "servers", path: "localModelServers.list" },
    {
      key: "test",
      path: "localModelServers.test",
      args: [{ name: "QA-B", baseUrl: "http://127.0.0.1:9/v1", apiKey: null, gpuStatusUrl: null }],
    },
    // Port 9 is on the Fetch "bad ports" list (Electron's undici fails before it connects); a normal closed port too.
    {
      key: "testClosed",
      path: "localModelServers.test",
      args: [{ name: "QA-B", baseUrl: "http://127.0.0.1:47231/v1", apiKey: null, gpuStatusUrl: null }],
    },
    { key: "acpInstalled", path: "acpRegistry.installed" },
    { key: "acpStatus", path: "acpRegistry.status" },
  ],
};

const AUTH_WAIT_MS = 15_000;

/** `auth.getState` until `done(status)` or the time is up; the last answer. */
async function authStateUntil(
  context: ScenarioContext,
  done: (status: string) => boolean,
): Promise<StepResult | undefined> {
  const deadline = Date.now() + AUTH_WAIT_MS;
  for (;;) {
    const result = (await runSteps(context, [{ key: "state", path: "auth.getState" }])).state;
    const value = result?.value;
    const status = value && typeof value === "object" && !Array.isArray(value) ? value.status : null;
    if ((typeof status === "string" && done(status)) || Date.now() > deadline) return result;
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
}

async function fileText(path: string): Promise<string | null> {
  const deadline = Date.now() + AUTH_WAIT_MS;
  while (Date.now() < deadline) {
    if (existsSync(path)) {
      const text = readFileSync(path, "utf8").trim();
      if (text) return text;
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  return null;
}

/** The mock's calls since `from`, as a sorted set (background calls interleave differently in the two apps). */
function callsSince(mock: AccountMock, from: number): Json {
  const seen = new Set<string>();
  for (const call of mock.calls.slice(from)) {
    const body = call.bodyKeys ? ` {${call.bodyKeys.join(",")}}` : "";
    seen.add(`${call.method} ${call.path}${body} bearer:${call.bearer}`);
  }
  return [...seen].sort();
}

const AUTH_SIGN_IN: Scenario = {
  id: "qab-auth-sign-in",
  phase: "first",
  title:
    "Account sign-in (AUTH) against the loopback account mock: service URL, browser sign-in with PKCE, profile, sessions, logout",
  async run(context): Promise<ScenarioReturn> {
    const mock = await startAccountMock();
    const pairs = placeholders(context);
    const outcome: Outcome = {};
    const take = (key: string, result: StepResult | undefined) => {
      outcome[key] = outcomeOf(result, pairs);
    };
    const batch = async (steps: Step[]) => {
      const results = await runSteps(context, steps);
      for (const step of steps) take(step.key, results[step.key]);
    };
    const notStarting = (status: string) => status !== "loading" && status !== "signing_in";
    try {
      take("before", await authStateUntil(context, notStarting));
      let mark = mock.calls.length;
      await batch([{ key: "setUrl", path: "auth.setServiceUrl", args: [mock.origin] }]);
      take("configured", await authStateUntil(context, notStarting));
      outcome.callsConfigure = callsSince(mock, mark);

      mark = mock.calls.length;
      await batch([{ key: "signIn", path: "auth.signIn" }]);
      const pageFile = context.env.CODEBOT_E2E_SIGN_IN_PAGE_FILE;
      const page = pageFile ? await fileText(pageFile) : null;
      outcome.page = pageFile
        ? page
          ? cleanText(page.replace(/[?#].*$/u, ""), pairs)
          : "<no page written>"
        : "<no page file>";
      if (page) {
        // The browser: open the page; the mock sends it back to the app's loopback with the code.
        const answer = await fetch(page, { redirect: "follow", signal: AbortSignal.timeout(AUTH_WAIT_MS) }).then(
          (response) => response.status,
          (error: unknown) => `error: ${error instanceof Error ? error.message : String(error)}`,
        );
        outcome.browser = answer;
      }
      take("signedIn", await authStateUntil(context, (status) => status === "signed_in" || status === "error"));
      outcome.pkce = mock.pkce;
      outcome.callsSignIn = callsSince(mock, mark);

      mark = mock.calls.length;
      await batch([
        { key: "updateName", path: "auth.updateName", args: ["E2E Tester 2"] },
        { key: "updateChatColor", path: "auth.updateChatColor", args: ["#3366ff"] },
        { key: "updateChatColorBad", path: "auth.updateChatColor", args: ["blue"] },
        { key: "sessions", path: "auth.listAccountSessions" },
        { key: "mobileLink", path: "auth.getMobileConnectLink" },
        { key: "logout", path: "auth.logout" },
        { key: "afterLogout", path: "auth.getState" },
      ]);
      outcome.callsAccount = callsSince(mock, mark);
      outcome.liveSessions = mock.liveSessions();
    } finally {
      // Leave the profile as it was: signed out, no service URL (other scenarios expect the signed-out answers).
      const results = await runSteps(context, [
        { key: "logout", path: "auth.logout" },
        { key: "reset", path: "auth.setServiceUrl", args: [null] },
      ]).catch((): Record<string, StepResult> => ({}));
      outcome.reset = outcomeOf(results.reset, pairs);
      await mock.close();
    }
    return { outcome, evidence: { calls: mock.calls.length } };
  },
};

export const QA_B_SCENARIOS: Scenario[] = [
  PROVIDER_ADMIN,
  HOST_ADMIN,
  HOST,
  SERVERS,
  VOICE,
  LIVE_PAGES,
  VAULT,
  STORAGE,
  CLIENT_B,
]
  .map(scenario)
  .concat(AUTH_SIGN_IN);
