import { mkdir } from "node:fs/promises";
import { dirname, join, sep } from "node:path";
import {
  type Json,
  NOT_IMPLEMENTED_IN_SHELL,
  type Outcome,
  type Scenario,
  type ScenarioContext,
  type ScenarioReturn,
} from "../harness/scenario";
import { TELEGRAM_CHAT_ID, TELEGRAM_TOKEN } from "../mocks/telegram";

const STEP_MS = 15_000;
const EVENT_MS = 1_500;
const LOAD_MS = 30_000;
export const NOT_READY = "<not-ready:";
const UUID = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/giu;
const ISO_TIME = /\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?/gu;
const LOOPBACK_PORT = /\b(127\.0\.0\.1|localhost|\[::1\]):\d{2,5}\b/gu;

interface PortStep {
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

interface StepRun {
  results: Record<string, StepResult>;
  readyState: string;
  loadWaitMs: number;
}

interface PortArea {
  id: string;
  title: string;
  flagged?: Record<string, string>;
  prepare?: (context: ScenarioContext) => Promise<void>;
  steps: (context: ScenarioContext) => PortStep[];
}

export function notReadyChannel(value: unknown): string | null {
  return typeof value === "string" && value.startsWith(NOT_READY) ? value.slice(NOT_READY.length, -1) : null;
}

async function runSteps(context: ScenarioContext, steps: PortStep[]): Promise<StepRun> {
  const text = await context.page.evaluate(
    async ({ stepsJson, stepMs, eventMs, loadMs }) => {
      const loadStart = performance.now();
      while (document.readyState !== "complete" && performance.now() - loadStart < loadMs)
        await new Promise((done) => setTimeout(done, 100));
      const readyState = document.readyState;
      if (readyState === "complete" && performance.now() - loadStart > 1)
        await new Promise((done) => setTimeout(done, 250));
      const loadWaitMs = Math.round(performance.now() - loadStart);
      type Value = string | number | boolean | null | Value[] | { [key: string]: Value };
      const list: { key: string; path: string; args?: Value[]; event?: string }[] = JSON.parse(stepsJson);
      const results: Record<string, { value?: Value; error?: string; events?: Value[]; missing?: boolean }> = {};
      for (const step of list) {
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
              events.push(JSON.parse(JSON.stringify(payload ?? null) ?? "null")),
            );
        }
        const args: Value[] = JSON.parse(JSON.stringify(step.args ?? []), (_name: string, value: Value) => {
          if (typeof value !== "string" || !value.startsWith("$ref:")) return value;
          const [key = "", ...path] = value.slice(5).split(".");
          let found: Value | undefined = results[key]?.value;
          for (const part of path)
            found = typeof found === "object" && found !== null && !Array.isArray(found) ? found[part] : undefined;
          return found ?? null;
        });
        const entry: { value?: Value; error?: string; events?: Value[] } = {};
        let timer: ReturnType<typeof setTimeout> | undefined;
        const late = new Promise<never>((_, reject) => {
          timer = setTimeout(() => reject(new Error(`no answer within ${stepMs} ms`)), stepMs);
        });
        try {
          entry.value = JSON.parse(
            JSON.stringify((await Promise.race([Promise.resolve(target.apply(owner, args)), late])) ?? null) ?? "null",
          );
        } catch (error) {
          entry.error = error instanceof Error ? error.message : String(error);
        } finally {
          clearTimeout(timer);
        }
        if (step.event) {
          const end = performance.now() + eventMs;
          while (events.length === 0 && performance.now() < end) await new Promise((done) => setTimeout(done, 50));
          await new Promise((done) => setTimeout(done, 100));
          entry.events = events.slice();
          if (typeof stop === "function") stop();
        }
        results[step.key] = entry;
      }
      return JSON.stringify({ results, readyState, loadWaitMs });
    },
    { stepsJson: JSON.stringify(steps), stepMs: STEP_MS, eventMs: EVENT_MS, loadMs: LOAD_MS },
  );
  const parsed: StepRun = JSON.parse(text);
  return parsed;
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

function cleanError(text: string, pairs: [string, string][]): string {
  return cleanText(
    text.replace(/^Error invoking remote method '[^']+': /u, "").replace(/\[ref:[^\]]+\]/gu, "[ref]"),
    pairs,
  );
}

function outcomeOf(result: StepResult | undefined, pairs: [string, string][]): Json {
  if (!result) return "<no result>";
  if (result.missing) return "<no method>";
  if (result.error !== undefined) {
    const missing = NOT_IMPLEMENTED_IN_SHELL.exec(result.error);
    return missing ? `${NOT_READY}${missing[1]}>` : { error: cleanError(result.error, pairs) };
  }
  const out: { [key: string]: Json } = { value: normalize(result.value ?? null, pairs) };
  if (result.events) out.events = normalize(result.events, pairs);
  return out;
}

function portScenario(area: PortArea): Scenario {
  return {
    id: area.id,
    phase: "first",
    title: area.title,
    async run(context): Promise<ScenarioReturn> {
      await area.prepare?.(context);
      const steps = area.steps(context);
      const { results, readyState, loadWaitMs } = await runSteps(context, steps);
      const pairs = placeholders(context);
      const outcome: Outcome = {};
      const notReady = new Set<string>();
      for (const step of steps) {
        const value = outcomeOf(results[step.key], pairs);
        const channel = notReadyChannel(value);
        if (channel) notReady.add(channel);
        outcome[step.key] = value;
      }
      return { outcome, evidence: { steps: steps.length, notReady: [...notReady], readyState, loadWaitMs } };
    },
  };
}

const LOCAL = "local";
const ref = (path: string) => `$ref:${path}`;

const PREFS: PortArea = {
  id: "port-prefs",
  title:
    "Preferences: app info, setup state and the app preference files (read, change, read back, bad value, restore)",
  steps: () => [
    { key: "info", path: "getAppInfo" },
    { key: "setup", path: "getSetupState" },
    { key: "agentDefaults", path: "getAgentDefaults" },
    { key: "memoryLimit", path: "getAgentMemoryLimitPreference" },
    { key: "busyMode", path: "getBusyMessageModePreference" },
    { key: "approval", path: "getApprovalAutomation" },
    { key: "appearance", path: "getAppAppearancePreference" },
    { key: "behavior", path: "getAppBehaviorPreference" },
    { key: "sessionReuse", path: "getRemoteSessionReusePreference" },
    { key: "sessionReuseSet", path: "setRemoteSessionReusePreference", args: [{ keepBetweenRuns: false }] },
    { key: "sessionReuseRead", path: "getRemoteSessionReusePreference" },
    { key: "sessionReuseRestore", path: "setRemoteSessionReusePreference", args: [ref("sessionReuse")] },
    { key: "language", path: "getAppLanguagePreference" },
    {
      key: "languageSet",
      path: "setAppLanguagePreference",
      args: [{ language: "de" }],
      event: "onAppLanguagePreference",
    },
    { key: "languageRead", path: "getAppLanguagePreference" },
    { key: "languageBad", path: "setAppLanguagePreference", args: [{ language: "xx" }] },
    { key: "languageRestore", path: "setAppLanguagePreference", args: [ref("language")] },
    { key: "logo", path: "getAppLogoColorPreference" },
    { key: "logoSet", path: "setAppLogoColorPreference", args: [{ color: "gold" }], event: "onAppLogoColorPreference" },
    { key: "logoRead", path: "getAppLogoColorPreference" },
    { key: "logoBad", path: "setAppLogoColorPreference", args: [{ color: "plaid" }] },
    { key: "logoRestore", path: "setAppLogoColorPreference", args: [ref("logo")] },
    { key: "size", path: "getAppInterfaceSizePreference" },
    {
      key: "sizeSet",
      path: "setAppInterfaceSizePreference",
      args: [{ percent: 125 }],
      event: "onAppInterfaceSizePreference",
    },
    { key: "sizeRead", path: "getAppInterfaceSizePreference" },
    { key: "sizeBad", path: "setAppInterfaceSizePreference", args: [{ percent: 33 }] },
    { key: "sizeRestore", path: "setAppInterfaceSizePreference", args: [ref("size")] },
    { key: "links", path: "getExternalLinkPreference" },
    { key: "linksSet", path: "setExternalLinkPreference", args: [{ target: { kind: "codebot" } }] },
    { key: "linksRead", path: "getExternalLinkPreference" },
    { key: "linksRestore", path: "setExternalLinkPreference", args: [ref("links")] },
  ],
};

const PROJECTS: PortArea = {
  id: "port-projects",
  title: "Projects: list, create, read, rename, activity, archive, restore, delete (local server)",
  prepare: async (context) => {
    await mkdir(join(context.workspace, "port-project"), { recursive: true });
  },
  steps: (context) => [
    { key: "listBefore", path: "projects.list" },
    {
      key: "create",
      path: "projects.create",
      args: [
        { name: "E2E port project", mainFolder: join(context.workspace, "port-project"), instructions: "Be brief." },
      ],
      event: "projects.onChanged",
    },
    { key: "get", path: "projects.get", args: [ref("create.project.id")] },
    {
      key: "update",
      path: "projects.update",
      args: [{ projectId: ref("create.project.id"), name: "E2E port project renamed", instructions: "One line." }],
    },
    { key: "listAfterCreate", path: "projects.list" },
    { key: "activity", path: "projects.listActivity" },
    { key: "archive", path: "projects.archive", args: [ref("create.project.id")] },
    { key: "restore", path: "projects.restore", args: [ref("create.project.id")] },
    { key: "delete", path: "projects.delete", args: [ref("create.project.id")] },
    { key: "listAfterDelete", path: "projects.list" },
    { key: "getDeleted", path: "projects.get", args: [ref("create.project.id")] },
  ],
};

const AUTH: PortArea = {
  id: "port-auth",
  title: "Account: sign-in state, service settings and the signed-out answers of the account calls",
  steps: () => [
    { key: "state", path: "auth.getState" },
    { key: "service", path: "auth.getServiceSettings" },
    { key: "mobileLink", path: "auth.getMobileConnectLink" },
    { key: "ownerTransfers", path: "auth.listOwnerTransfers" },
    { key: "sessions", path: "auth.listAccountSessions" },
    { key: "devices", path: "auth.listMobileConnectedDevices" },
  ],
};

const SERVERS: PortArea = {
  id: "port-servers",
  title: "Servers: the local server entry, presence, direct threads, members and invites, bad invite links",
  steps: () => [
    { key: "list", path: "servers.list" },
    { key: "presence", path: "servers.getPresence" },
    { key: "directThreads", path: "servers.listDirectThreads" },
    { key: "pendingInvite", path: "servers.takePendingInvite" },
    { key: "members", path: "servers.listMembers", args: [LOCAL] },
    { key: "invites", path: "servers.listInvites", args: [LOCAL] },
    { key: "previewBad", path: "servers.previewInvite", args: [{ inviteUrl: "not an invite" }] },
    { key: "joinBad", path: "servers.join", args: [{ inviteUrl: "not an invite" }] },
  ],
};

const MESSAGING: PortArea = {
  id: "port-messaging",
  title: "Messaging: direct mode, the platform overviews, the WhatsApp link state, a direct probe against the mock",
  flagged: { directMode: "CODEBOT_RUST_MESSAGING", probe: "CODEBOT_RUST_MESSAGING" },
  steps: () => [
    { key: "directMode", path: "messaging.getDirectMode" },
    { key: "telegram", path: "messaging.getTelegramOverview" },
    { key: "discord", path: "messaging.getDiscordOverview" },
    { key: "slack", path: "messaging.getSlackOverview" },
    { key: "whatsapp", path: "messaging.getWhatsAppOverview" },
    { key: "whatsappLink", path: "messaging.getWhatsAppLinkState" },
    {
      key: "probe",
      path: "messaging.probeDirect",
      args: [{ platform: "telegram", botToken: TELEGRAM_TOKEN, place: String(TELEGRAM_CHAT_ID) }],
    },
  ],
};

const PROVIDER_ADMIN: PortArea = {
  id: "port-provider-admin",
  title: "Provider admin: runtimes, provider use, default provider, custom providers, API key state, detection",
  steps: () => [
    { key: "runtimes", path: "providerAdmin.getRuntimes", args: [LOCAL] },
    { key: "providerUse", path: "providerAdmin.providerUse", args: [LOCAL] },
    { key: "defaultProvider", path: "providerAdmin.hostDefaultProvider", args: [LOCAL] },
    { key: "customProviders", path: "providerAdmin.listCustomProviders", args: [LOCAL] },
    { key: "apiKeyCodex", path: "providerAdmin.getApiKeyState", args: ["codex", LOCAL] },
    { key: "apiKeyClaude", path: "providerAdmin.getApiKeyState", args: ["claude", LOCAL] },
    { key: "localCustomProviders", path: "customProviders.list" },
    { key: "runtimeStatus", path: "providerRuntimes.getStatus" },
    { key: "detection", path: "providerDetection.getSettings", args: [LOCAL] },
  ],
};

const VOICE: PortArea = {
  id: "port-voice",
  title: "Voice: settings, model and speech status, voice server; settings saved and read back",
  steps: () => [
    { key: "settings", path: "voice.getSettings" },
    { key: "model", path: "voice.getModelStatus" },
    { key: "models", path: "voice.getModelStatuses" },
    { key: "speech", path: "voice.getSpeechSettings" },
    { key: "speechModel", path: "voice.getSpeechModelStatus" },
    { key: "server", path: "voice.getServer" },
    {
      key: "settingsSave",
      path: "voice.setSettings",
      args: [{ modelId: ref("settings.modelId"), language: ref("settings.language") }],
    },
    { key: "settingsRead", path: "voice.getSettings" },
  ],
};

const CONNECTORS: PortArea = {
  id: "port-connectors",
  title: "Connectors: GitHub, Bitwarden and 1Password status, the password manager list (this app and the host)",
  steps: () => [
    { key: "github", path: "githubConnector.status" },
    { key: "githubHost", path: "githubConnector.hostStatus", args: [LOCAL] },
    { key: "bitwarden", path: "bitwardenConnector.status" },
    { key: "onePassword", path: "onePasswordConnector.status" },
    { key: "passwordManagers", path: "passwordManagers.list" },
    { key: "passwordManagersHost", path: "passwordManagers.hostList", args: [LOCAL] },
  ],
};

const CATALOG: PortArea = {
  id: "port-catalog",
  title: "Catalog: local skills, custom agents and their use, ACP registry state, marketplace lists (offline)",
  steps: () => [
    { key: "localSkills", path: "skills.localList" },
    { key: "customAgents", path: "customAgents.list", args: [LOCAL] },
    { key: "customAgentUsage", path: "customAgents.usage" },
    { key: "acpInstalled", path: "acpRegistry.installed", args: [LOCAL] },
    { key: "acpStatus", path: "acpRegistry.status", args: [LOCAL] },
    { key: "templateLink", path: "agentTemplates.takePendingLink" },
    { key: "marketplaceAgents", path: "marketplaceAgents.list" },
    { key: "marketplaceSkills", path: "skills.list" },
  ],
};

const AREAS = [PREFS, PROJECTS, AUTH, SERVERS, MESSAGING, PROVIDER_ADMIN, VOICE, CONNECTORS, CATALOG];

export const PORT_SCENARIOS: Scenario[] = AREAS.map(portScenario);

export const PORT_FLAGGED_STEPS: Record<string, Record<string, string>> = Object.fromEntries(
  AREAS.map((area) => [area.id, area.flagged ?? {}]),
);

export const PORT_SCENARIO_IDS = PORT_SCENARIOS.map((scenario) => scenario.id);
