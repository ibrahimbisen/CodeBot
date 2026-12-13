import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { EventEmitter } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative, resolve } from "node:path";
import { agentWelcomeMessage } from "@codebot/contracts/agent-welcome";
import { APP_LANGUAGES, type AppLanguage } from "@codebot/contracts/app-language";
import type { AgentEvent, AgentRuntimeSnapshot, AgentSummary } from "@codebot/contracts/ipc";
import {
  LIVE_ACTIVITY_PUSH_CODECS,
  LIVE_ACTIVITY_PUSH_ROUTES,
  type LiveActivityPushRegistration,
} from "@codebot/contracts/team-protocol/live-activity-push-v1";
import { PUSH_NOTIFICATION_WORKFLOWS_CAPABILITY } from "@codebot/contracts/team-protocol/push-notification-workflows-v1";
import {
  ANDROID_PUSH_NOTIFICATIONS_CODECS,
  ANDROID_PUSH_NOTIFICATIONS_ROUTES,
  type AndroidPushNotificationRegistration,
} from "@codebot/contracts/team-protocol/push-notifications-android-v1";
import {
  PUSH_NOTIFICATIONS_CODECS,
  PUSH_NOTIFICATIONS_ROUTES,
  type PushNotificationRegistration,
} from "@codebot/contracts/team-protocol/push-notifications-v1";
import {
  createFormat,
  formatLocale,
  localeDirection,
  resolveLocale,
  TRANSLATED_LOCALES,
  translateFor,
} from "@codebot/i18n";
import { preferredLanguageName } from "@codebot/i18n/languages";
import { mobileTranslateFor } from "@codebot/i18n/mobile";
import { createCodeBotLogger } from "@codebot/logging";
import {
  encodeLiveActivityBytes,
  LIVE_ACTIVITY_SECRET_BYTES,
  liveActivityKeys,
} from "@codebot/team-client/live-activity-seal";
import { pushNotificationKeys } from "@codebot/team-client/push-notification-seal";
import { Effect } from "effect";
import { ProviderSignInWaits } from "../src/backend/agent/provider-sign-in-waits";
import { LanguageService } from "../src/main/language-service";
import { LiveActivityPushService } from "../src/main/live-activity-push";
import { PushNotificationService } from "../src/main/push-notifications";
import { savedWebLanguage } from "../src/renderer/src/features/web-client/web-language-preference";
import { openSealedLiveActivity } from "./phone-live-activity-open";

const ROOT = resolve(import.meta.dirname, "..");
const OUT = join(ROOT, ".codebot-build/english-only-e2e");
const MESSAGES = join(ROOT, "packages/i18n/src/messages");
const CODE_ROOTS = ["src", "packages", "apps/auth-api/src", "scripts", ".storybook"];
const SKIPPED_DIRECTORIES = new Set(["node_modules", "dist", "build", "out", ".expo"]);
const DEADLINE_MS = 20_000;
const AGENT = "agent-a";
const MEMBER = "member";
const logger = createCodeBotLogger("english-only-e2e");

const FORMER_LANGUAGES = APP_LANGUAGES.filter((language) => language !== "system" && language !== "en");
const SYSTEM_LOCALES = [
  ...FORMER_LANGUAGES.map((language) => `${language}-${language.toUpperCase()}`),
  "pt-BR",
  "zh-Hant-TW",
  "sv-SE",
  "en-US",
  "",
  "not a locale",
];
const PHONE_LOCALES = ["ru-RU", "ar-EG", "he", "zh-Hans-CN", "x".repeat(35)];
const REMOVED_MODULES = [
  "app-catalogs",
  "source-catalogs",
  "format-catalogs",
  "lazy-catalogs",
  "locale-loading",
  "mobile-catalogs",
  "i18n/vite-plugin",
  "whats-new-translations",
];

const steps: { name: string; passed: boolean; detail?: unknown }[] = [];

async function step(name: string, run: () => Promise<unknown> | unknown): Promise<void> {
  try {
    steps.push({ name, passed: true, detail: await run() });
  } catch (error) {
    steps.push({ name, passed: false, detail: error instanceof Error ? error.message : String(error) });
    throw error;
  }
}

function files(directory: string): string[] {
  if (!existsSync(directory)) return [];
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return SKIPPED_DIRECTORIES.has(entry.name) ? [] : files(path);
    return /\.(?:ts|tsx|mts|mjs|js)$/.test(entry.name) ? [path] : [];
  });
}

const events = new EventEmitter<{ event: [AgentEvent] }>();
const failedTurns: { agentId: string; turnId: string }[] = [];
const agent: AgentSummary = {
  id: AGENT,
  name: "Agent A",
  title: "",
  description: "",
  notifications: true,
  provider: "codex",
  model: "gpt-5.5",
  reasoningEffort: "medium",
  threadId: AGENT,
  workspacePath: "",
  preview: "",
  updatedAt: null,
  avatarSeed: AGENT,
  avatarHue: null,
  avatarUrl: null,
};

function snapshot(): AgentRuntimeSnapshot {
  const { id, name, notifications, preview, avatarSeed, avatarHue, avatarUrl } = agent;
  return {
    agents: [
      { id, name, notifications, preview, updatedAt: "2026-12-01T00:00:00.000Z", avatarSeed, avatarHue, avatarUrl },
    ],
    activeTurns: [],
    work: [],
    latestMessages: [],
    attentionComplete: true,
    pendingPrompts: [],
    pendingApprovals: [],
    pendingBrowserTakeovers: [],
    failedTurns,
  };
}

const agents = {
  on: (_name: "event", listener: (event: AgentEvent) => void) => events.on("event", listener),
  off: (_name: "event", listener: (event: AgentEvent) => void) => events.off("event", listener),
  listAgents: () => [agent],
  readConversationPageFor: () => Effect.die(new Error("Previews are off in this check.")),
  readTask: () => {
    throw new Error("Previews are off in this check.");
  },
  getRuntimeSnapshot: snapshot,
  listConversationReads: () => ({}),
};

class Outbox<T> {
  readonly items: T[] = [];
  readonly #waiters = new Set<() => void>();

  add(item: T): void {
    this.items.push(item);
    for (const wake of this.#waiters) wake();
  }

  reach(count: number): Promise<T[]> {
    return new Promise((resolveItems, reject) => {
      const check = () => {
        if (this.items.length < count) return;
        clearTimeout(deadline);
        this.#waiters.delete(check);
        resolveItems(this.items);
      };
      const deadline = setTimeout(() => {
        this.#waiters.delete(check);
        reject(new Error(`${this.items.length} of ${count} sends before the deadline.`));
      }, DEADLINE_MS);
      this.#waiters.add(check);
      check();
    });
  }
}

const secret = new Uint8Array(randomBytes(LIVE_ACTIVITY_SECRET_BYTES));
const random = (size: number) => new Uint8Array(randomBytes(size));

function opened(sealed: string, keys: { seal: Uint8Array; tag: Uint8Array }): string {
  const text = openSealedLiveActivity(sealed, encodeLiveActivityBytes(keys.seal), encodeLiveActivityBytes(keys.tag));
  assert.ok(text, "The phone cannot open the send.");
  return text;
}

const sent = new Outbox<string>();
const phones = new PushNotificationService({
  agents,
  signInWaits: new ProviderSignInWaits(() => true),
  workflowNotices: new EventEmitter(),
  workflowDetail: () => Effect.succeed({ graph: { nodes: [], edges: [], strokes: [] }, title: "Workflow" }),
  workflowAllows: () => true,
  store: { list: () => [], replace: () => Effect.void },
  send: (request) =>
    Effect.sync(() => {
      const content: { body: string } = JSON.parse(opened(request.push.sealed, pushNotificationKeys(secret)));
      sent.add(`${request.push.sessionId}\u0000${content.body}`);
      return "sent" as const;
    }),
  hiddenAgentIds: () => new Set(),
  memberActive: () => true,
  lastUseElsewhere: () => null,
  atHostComputer: () => false,
  liveActivityShows: () => false,
  randomBytes: random,
  logger,
});

const activity = new Outbox<string>();
const liveActivity = new LiveActivityPushService({
  agents,
  send: (push) =>
    Effect.sync(() => {
      activity.add(push.sealed ? opened(push.sealed, liveActivityKeys(secret)) : "end");
      return "sent" as const;
    }),
  memberActive: () => true,
  randomBytes: random,
});

const readOptions = {
  excludeRoutineEvents: true,
  excludeRoutineRunEvents: true,
  excludeHostedSiteEvents: true,
  excludeRoutineQuietAnswers: true,
};

function decodeRequest(
  codecs: ReadonlyMap<string, { request: (value: unknown) => unknown }>,
  route: string,
  body: PushNotificationRegistration | AndroidPushNotificationRegistration | LiveActivityPushRegistration,
): void {
  const codec = codecs.get(route);
  assert.ok(codec, `${route} has no codec`);
  codec.request(body);
}

const english = translateFor("en");
const folder = mkdtempSync(join(tmpdir(), "codebot-english-only-"));
let passed = false;

try {
  await step("only English catalogs are in the package", () => {
    const folders = readdirSync(MESSAGES, { withFileTypes: true })
      .filter((entry) => entry.isDirectory())
      .map((entry) => entry.name);
    assert.deepEqual(folders, ["en"]);
    assert.deepEqual([...TRANSLATED_LOCALES], ["en"]);
    return { folders };
  });

  await step("no code imports a removed catalog or its loader", () => {
    const self = resolve(import.meta.filename);
    const catalogImport = new RegExp(`messages/(?:${FORMER_LANGUAGES.join("|")})/`);
    const moduleImport = new RegExp(`["'/](?:${REMOVED_MODULES.join("|")})(?:\\.ts)?["']`);
    const found: string[] = [];
    let scanned = 0;
    for (const root of CODE_ROOTS) {
      for (const path of files(join(ROOT, root))) {
        if (path === self) continue;
        scanned += 1;
        const text = readFileSync(path, "utf8");
        if (catalogImport.test(text) || moduleImport.test(text)) found.push(relative(ROOT, path));
      }
    }
    assert.deepEqual(found, []);
    assert.ok(scanned > 1000, `Only ${scanned} files were scanned`);
    return { scanned };
  });

  await step("a saved language other than English opens in English, stays saved and changes no file", async () => {
    const results: Record<string, string> = {};
    for (const language of FORMER_LANGUAGES) {
      const home = join(folder, `saved-${language}`);
      mkdirSync(home);
      const path = join(home, "codebot-language-preference-v1.json");
      const other = join(home, "settings.json");
      const saved = `${JSON.stringify({ version: 1, language })}\n`;
      const otherText = `${JSON.stringify({ theme: "dark", sendShortcut: "mod-enter" })}\n`;
      writeFileSync(path, saved);
      writeFileSync(other, otherText);
      const service = new LanguageService({ path, systemLocale: "en-US" });
      const preference = await Effect.runPromise(service.load());
      assert.equal(preference.language, language);
      assert.equal(service.locale, "en");
      assert.equal(service.translate("notification.failed"), english("notification.failed"));
      assert.equal(readFileSync(path, "utf8"), saved);
      assert.equal(readFileSync(other, "utf8"), otherText);
      assert.deepEqual(readdirSync(home).sort(), ["codebot-language-preference-v1.json", "settings.json"]);
      results[language] = service.translate("notification.failed");
    }
    return results;
  });

  await step("a damaged or unknown saved language opens in English", async () => {
    const results: Record<string, string> = {};
    for (const [name, text] of [
      ["unknown", JSON.stringify({ version: 1, language: "sv" })],
      ["damaged", "{"],
      ["newer", JSON.stringify({ version: 2, language: "ru" })],
    ] as const) {
      const path = join(folder, `${name}.json`);
      writeFileSync(path, text);
      const service = new LanguageService({ path, systemLocale: "ru-RU" });
      const preference = await Effect.runPromise(service.load());
      assert.equal(service.locale, "en");
      assert.equal(readFileSync(path, "utf8"), text);
      results[name] = preference.language;
    }
    return results;
  });

  await step("the web client reads a saved language other than English and shows English", () => {
    const results: Record<string, AppLanguage> = {};
    for (const value of [...FORMER_LANGUAGES, "sv", null]) {
      const storage = { getItem: (key: string) => (key === "codebot.web.language" ? value : null) };
      const language = savedWebLanguage(storage);
      assert.equal(resolveLocale(language, "en-US"), "en");
      results[String(value)] = language;
    }
    const broken = savedWebLanguage({
      getItem: () => {
        throw new Error("Storage is not available.");
      },
    });
    assert.equal(broken, "system");
    return results;
  });

  await step("a system language other than English shows English text, dates, numbers and plurals", async () => {
    const day = Date.UTC(2026, 11, 3, 15, 4);
    const results: Record<string, string> = {};
    for (const systemLocale of SYSTEM_LOCALES) {
      for (const language of ["system", ...FORMER_LANGUAGES] as const) {
        const locale = resolveLocale(language, systemLocale);
        assert.equal(locale, "en", `${language} on ${systemLocale}`);
        assert.equal(localeDirection(locale), "ltr");
      }
      const service = new LanguageService({ path: join(folder, "none.json"), systemLocale });
      await Effect.runPromise(service.load());
      assert.equal(service.translate("window.localHostTitle"), english("window.localHostTitle"));
      const intl = formatLocale("system", systemLocale);
      const format = createFormat("en", intl);
      const date = format.date(day, { timeZone: "UTC", year: "numeric", month: "long", day: "numeric" });
      const number = format.number(1234.5);
      if (systemLocale !== "en-US") {
        assert.equal(intl, "en", `${systemLocale} formats with ${intl}`);
      }
      assert.equal(date, "December 3, 2026", `${systemLocale}: ${date}`);
      assert.equal(number, "1,234.5", `${systemLocale}: ${number}`);
      assert.equal(format.list(["a", "b", "c"]), "a, b, and c");
      results[systemLocale || "(empty)"] = `${intl} ${date} ${number}`;
    }
    assert.equal(english("app.settingsPage.resultCount", { count: 1 }), "1 matching setting.");
    assert.match(english("app.settingsPage.resultCount", { count: 2 }), /^2 matching settings\.$/);
    assert.match(english("app.settingsPage.resultCount", { count: 0 }), /^0 matching settings\.$/);
    return results;
  });

  await step("a phone may still send any locale, and the server accepts it as before", () => {
    const pushSecret = encodeLiveActivityBytes(secret);
    for (const locale of PHONE_LOCALES) {
      decodeRequest(PUSH_NOTIFICATIONS_CODECS, PUSH_NOTIFICATIONS_ROUTES.register, {
        serverId: "fixture-server",
        token: "ab".repeat(32),
        environment: "development",
        secret: pushSecret,
        locale,
        away: true,
        level: "all",
        mutedUntil: null,
        preview: false,
        sound: "default",
        liveActivityStartedAt: null,
      });
      decodeRequest(ANDROID_PUSH_NOTIFICATIONS_CODECS, ANDROID_PUSH_NOTIFICATIONS_ROUTES.register, {
        serverId: "fixture-server",
        token: "android-token-".padEnd(40, "x"),
        secret: pushSecret,
        locale,
        away: true,
        level: "all",
        mutedUntil: null,
        preview: false,
        sound: "default",
      });
      decodeRequest(LIVE_ACTIVITY_PUSH_CODECS, LIVE_ACTIVITY_PUSH_ROUTES.register, {
        serverId: "fixture-server",
        token: "ab".repeat(32),
        environment: "development",
        secret: pushSecret,
        locale,
        away: true,
        photos: [],
      });
    }
    return { locales: PHONE_LOCALES };
  });

  await step("a phone with another language gets its push in English", async () => {
    phones.start();
    for (const locale of PHONE_LOCALES) {
      phones.register(
        locale,
        { memberId: MEMBER, protocol: 7, capabilities: new Set([PUSH_NOTIFICATION_WORKFLOWS_CAPABILITY]) },
        {
          platform: "android",
          value: {
            serverId: "fixture-server",
            token: `android-token-${locale.slice(0, 10)}-`.padEnd(40, "x"),
            secret: encodeLiveActivityBytes(secret),
            locale,
            away: true,
            level: "all",
            mutedUntil: null,
            preview: false,
            sound: "default",
          },
        },
      );
    }
    events.emit("event", {
      type: "turn-completed",
      agentId: AGENT,
      threadId: AGENT,
      turnId: "turn-1",
      status: "failed",
      origin: "user",
    });
    const items = await sent.reach(PHONE_LOCALES.length);
    const bodies = new Map(
      items.map((item) => {
        const [session = "", body = ""] = item.split("\u0000");
        return [session, body] as const;
      }),
    );
    assert.deepEqual([...bodies.keys()].sort(), [...PHONE_LOCALES].sort());
    for (const body of bodies.values()) assert.equal(body, english("notification.failed"));
    return Object.fromEntries(bodies);
  });

  await step("a Live Activity on a phone with another language is in English", async () => {
    failedTurns.push({ agentId: AGENT, turnId: "turn-live" });
    liveActivity.register(
      "activity-hebrew",
      { memberId: MEMBER, hiddenAgentIds: () => new Set(), readOptions },
      {
        serverId: "fixture-server",
        token: "activity-hebrew".padEnd(64, "0"),
        environment: "development",
        secret: encodeLiveActivityBytes(secret),
        locale: "he-IL",
        away: true,
        photos: [],
      },
    );
    await activity.reach(1);
    const title = mobileTranslateFor("en")("mobile.liveActivity.island.failureTitle");
    assert.ok(activity.items[0]?.includes(title), "The Live Activity does not show the English title");
    return { title };
  });

  await step("a new agent still greets the user in the language that the user chose or uses", () => {
    const cases = [
      { language: "ru", system: "en-US", expected: "Русский" },
      { language: "system", system: "de-DE", expected: "Deutsch" },
      { language: "system", system: "pt-BR", expected: "Português (Brasil)" },
      { language: "system", system: "sv-SE", expected: "English" },
      { language: "en", system: "ja-JP", expected: "English" },
    ] as const;
    for (const item of cases) {
      const name = preferredLanguageName(item.language, item.system);
      assert.equal(name, item.expected, `${item.language} on ${item.system}`);
      assert.ok(agentWelcomeMessage({ language: name }).includes(`Write in ${item.expected},`));
    }
    return { cases: cases.length };
  });
  passed = true;
} finally {
  await Effect.runPromise(phones.dispose());
  await Effect.runPromise(liveActivity.dispose());
  rmSync(folder, { recursive: true, force: true });
  mkdirSync(OUT, { recursive: true });
  writeFileSync(join(OUT, "report.json"), `${JSON.stringify({ passed, steps }, null, 2)}\n`);
  logger.info(`english-only-e2e: ${passed ? "passed" : "failed"} (${join(OUT, "report.json")})`);
}
