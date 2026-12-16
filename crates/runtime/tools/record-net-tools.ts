// biome-ignore-all lint: fixture recorder script, run by hand with bun; it feeds loose JSON to the code under test.
// Records tests/fixtures/net-tools.json from the REAL TypeScript for the network tools of src/tools/net:
//  * the pure parts: the messaging argument parsers (`parseMessagingOutboundTool`, `parseMessagingTool`,
//    `isMessagingOutboundCall`, `boundedHistory`) on random arguments, and the feedback contract (`parseFeedback`,
//    the GitHub form links, `feedbackPreview`, `bugReportProviderFacts`);
//  * scenarios that run `CodeBotToolRouter.handle` itself for web_search, read_video, send_feedback,
//    withdraw_feedback, the messaging tools, the MCP server tools and the user MCP tool call. Every service the
//    router reaches is a fake built from the scenario's `state`; the fakes log their side effects. The Rust replay
//    (tests/net_tools.rs) builds the same fakes from the same state and compares the answer and the effects.
// Run from the repo root:  bun crates/runtime/tools/record-net-tools.ts
import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { Effect } from "effect";
import { ADVANCED_FEATURE_IDS } from "../../../packages/contracts/src/ipc-advanced-features";
import {
  bugReportFormUrl,
  bugReportProviderFacts,
  featureRequestFormUrl,
  feedbackPreview,
  mobileBugReportFormUrl,
  parseFeedback,
} from "../../../packages/contracts/src/feedback";
import { sourceText } from "../../../packages/i18n/src/source-text";
import { configureAdvancedFeatureGate } from "../../../src/backend/agent/advanced-feature-gate";
import { CodeBotToolRouter } from "../../../src/backend/agent/codebot-tool-router";
import { ToolOperationFailed } from "../../../src/backend/agent/tool-operation";
import {
  boundedHistory,
  isMessagingOutboundCall,
  parseMessagingOutboundTool,
  parseMessagingTool,
} from "../../../src/backend/messaging/messaging-tools";
import { MessagingThreads } from "../../../src/backend/messaging/messaging-threads";

const out = join(dirname(fileURLToPath(import.meta.url)), "..", "tests", "fixtures");
mkdirSync(out, { recursive: true });

const NOW = Date.parse("2026-06-01T12:00:00.000Z");
Date.now = () => NOW;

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
const r = rng(20261209);
const pick = <T>(l: readonly T[]): T => l[Math.floor(r() * l.length)] as T;
const chance = (p: number) => r() < p;
const plain = (v: any) => (v === undefined ? null : JSON.parse(JSON.stringify(v)));

// ---------------------------------------------------------------- messaging parsers
const STRINGS = [
  "", " ", "a", "  padded  ", "C123", "x".repeat(128), "x".repeat(129), "日本語", "😀".repeat(70), "\t", "slack-1",
  "1712345678.000100", "t42",
];
const URLS = [
  "https://example.com/a", " http://example.com ", "ftp://example.com", "example.com", "https://", "https://exa mple.com",
  "HTTPS://EXAMPLE.COM/x", "https://example.com/\tpath", `https://example.com/${"p".repeat(2050)}`, "javascript:alert(1)",
  "http://[::1]/", "https://例え.jp/",
];
const DATES = [
  "2026-01-02T03:04:05Z", "2026-01-02T03:04:05.123456+05:30", "2026-01-02", "2026-01-02T03:04Z", "2024-02-29T00:00:00Z",
  "2026-02-29T00:00:00Z", "2026-01-02T03:04:05.5-01:00", "0000-01-01T00:00:00+01:00", "nope",
];
function anyValue(): any {
  return pick([undefined, null, true, 0, 1, 2.5, -1, 101, 100, "", "text", [], {}, ["a"], { a: 1 }, 16777215, 16777216]);
}
function maybe<T>(p: number, f: () => T): T | undefined {
  return chance(p) ? f() : undefined;
}
function text(): any {
  return chance(0.85) ? pick(STRINGS) : anyValue();
}
function embedText(max: number): any {
  return chance(0.8) ? pick(["Title", "  t  ", "", " ", "x".repeat(max), "x".repeat(max + 1), "😀"]) : anyValue();
}
function embedUrl(): any {
  return chance(0.85) ? pick(URLS) : anyValue();
}
function embed(): any {
  if (chance(0.05)) return anyValue();
  const e: any = {};
  if (chance(0.5)) e.title = embedText(256);
  if (chance(0.4)) e.description = embedText(4096);
  if (chance(0.2)) e.url = embedUrl();
  if (chance(0.2)) e.color = pick([0, 16777215, 16777216, -1, 1.5, "red", 255]);
  if (chance(0.15)) e.timestamp = chance(0.8) ? pick(DATES) : anyValue();
  if (chance(0.2))
    e.author = chance(0.85)
      ? { ...(chance(0.9) ? { name: embedText(256) } : {}), ...(chance(0.3) ? { url: embedUrl() } : {}), ...(chance(0.2) ? { icon_url: embedUrl() } : {}), ...(chance(0.05) ? { extra: 1 } : {}) }
      : anyValue();
  if (chance(0.15)) e.footer = { ...(chance(0.9) ? { text: embedText(2048) } : {}), ...(chance(0.3) ? { icon_url: embedUrl() } : {}) };
  if (chance(0.15)) e.thumbnail = chance(0.9) ? { url: embedUrl() } : anyValue();
  if (chance(0.15)) e.image = { url: embedUrl(), ...(chance(0.1) ? { width: 1 } : {}) };
  if (chance(0.25)) {
    const n = pick([0, 1, 2, 25, 26]);
    e.fields = Array.from({ length: n }, () =>
      chance(0.9)
        ? { name: embedText(256), value: embedText(1024), ...(chance(0.3) ? { inline: pick([true, false, "yes"]) } : {}) }
        : anyValue(),
    );
  }
  if (chance(0.05)) e.bogus = "x";
  if (chance(0.03)) e["2"] = "index key";
  return e;
}
function messagingArgs(tool: string): any {
  if (chance(0.04)) return pick([undefined, null, "x", 5, [], true]);
  const a: any = {};
  const keys =
    tool === "messaging_post"
      ? ["connection", "place", "replyTo", "text", "files", "embeds"]
      : tool === "messaging_list_places"
        ? ["connection"]
        : tool === "messaging_remember"
          ? ["text", "memoryId"]
          : tool === "messaging_forget_memory"
            ? ["memoryId"]
            : ["connection", "place", "scope", "limit", "query", "before"];
  for (const key of keys) {
    if (!chance(key === "connection" || key === "place" ? 0.7 : 0.45)) continue;
    switch (key) {
      case "text":
        a.text = chance(0.8) ? pick(["hello", "  hi  ", "", "   ", "x".repeat(500), "x".repeat(501), "x".repeat(8001)]) : anyValue();
        break;
      case "files":
        a.files = chance(0.85)
          ? Array.from({ length: pick([0, 1, 2, 10, 11]) }, () => (chance(0.9) ? pick(["a.txt", "", "/tmp/x.png", "p".repeat(4097)]) : anyValue()))
          : anyValue();
        break;
      case "embeds":
        a.embeds = chance(0.85) ? Array.from({ length: pick([0, 1, 1, 2, 3, 10, 11]) }, embed) : anyValue();
        if (Array.isArray(a.embeds) && chance(0.08))
          a.embeds = Array.from({ length: 2 }, () => ({ description: "d".repeat(3500) }));
        break;
      case "scope":
        a.scope = chance(0.8) ? pick(["channel", "conversation", "thread"]) : anyValue();
        break;
      case "limit":
        a.limit = pick([1, 30, 100, 0, 101, 2.5, "5", null]);
        break;
      case "query":
        a.query = chance(0.8) ? pick(["deploy", "  spaced  ", "", " ", "q".repeat(200), "q".repeat(201)]) : anyValue();
        break;
      case "before":
        a.before = chance(0.85) ? pick(DATES) : anyValue();
        break;
      default:
        a[key] = text();
    }
  }
  if (chance(0.07)) a.unknown = 1;
  if (chance(0.03)) a.other = "x";
  return a;
}
const MESSAGING_TOOLS = [
  "messaging_post", "messaging_post", "messaging_history", "messaging_history", "messaging_list_places",
  "messaging_remember", "messaging_forget_memory", "messaging_other",
];
const messagingParse: any[] = [];
for (let i = 0; i < 1000; i++) {
  const tool = pick(MESSAGING_TOOLS);
  const raw = messagingArgs(tool);
  // parse what the fixture keeps: JSON has no undefined inside arrays and objects
  const args = raw === undefined ? undefined : JSON.parse(JSON.stringify(raw));
  messagingParse.push({
    tool,
    args: plain(args),
    argsMissing: args === undefined,
    isOutbound: isMessagingOutboundCall(tool, args),
    outbound: plain(parseMessagingOutboundTool(tool, args)),
    inbound: plain(parseMessagingTool(tool, args)),
  });
}
const histories: any[] = [];
for (let i = 0; i < 40; i++) {
  const messages = Array.from({ length: pick([0, 1, 3, 15, 30]) }, (_, n) => ({
    id: `m${n}${"i".repeat(Math.floor(r() * 3))}`,
    authorName: pick(["Ann", "Bob", "日本", "😀 Zed"]),
    text: pick(["hi", "", "hello there", "x".repeat(1999), "x".repeat(2000), "x".repeat(2001), "😀".repeat(1001)]),
    sentAt: "2026-01-01T00:00:00.000Z",
    ...(chance(0.3)
      ? { files: Array.from({ length: pick([0, 1, 2]) }, () => ({ name: pick(["a.png", "b\n\"q\".txt"]), ...(chance(0.5) ? { path: pick(["/tmp/a.png", ""]) } : {}), mimeType: "x" })) }
      : {}),
  }));
  histories.push({ messages, out: plain(boundedHistory(messages)) });
}

// ---------------------------------------------------------------- feedback contract
const FACT_STRINGS = ["1.2.3", "", " ", "macOS 15 (arm64)", "x".repeat(200), "x".repeat(201)];
function feedbackInput(): any {
  const kind = pick(["bug", "idea", "bug", "idea", "other", undefined]);
  const v: any = { kind };
  // the first value of each list is valid, so most reports parse
  const put = (key: string, values: any[]) => {
    if (chance(0.95)) v[key] = chance(0.85) ? values[0] : pick(values);
  };
  put("title", ["Crash", " ", "", "t".repeat(200), "t".repeat(201), 5]);
  put("version", FACT_STRINGS);
  put("os", FACT_STRINGS);
  put("providerVersion", [...FACT_STRINGS, null]);
  put("model", ["gpt", null, 3]);
  put("effort", ["high", null]);
  put("recentErrors", ["", "e".repeat(1500), "e".repeat(1501), null]);
  put("host", ["Desktop app", "Server", "Cloud", null]);
  put("surface", ["Phone app", "Web app", "TV", null]);
  put("foundBy", ["user", "agent", "bot", null]);
  put("sameAs", [1, 0, 2.5, 42, null, "3"]);
  put("platform", ["macOS", "Windows", "Linux", "Web client", "BeOS"]);
  put("installSource", ["Built from source", "Other", "Store"]);
  put("provider", ["Grok", "Cursor", "Not related to a provider", "Codex"]);
  put("type", ["New feature", "Other", null]);
  put("proposal", ["Add it", "", "p".repeat(1001)]);
  put("problem", ["It hurts", "", null]);
  put("description", ["Broke", "", " ", "d".repeat(1000)]);
  put("reproduction", ["Click", null]);
  put("area", ["Browser", "Moon", null]);
  put("severity", ["Data loss", "Meh", null]);
  put("frequency", ["Sometimes", "Never", null]);
  put("regression", ["Yes", "Maybe", null]);
  if (chance(0.3))
    v.phone = pick([
      null,
      { platform: "iOS", appVersion: "1.0", system: "iOS 18", network: "Wi-Fi", log: "log" },
      { platform: "Android", appVersion: "", system: "A", network: "n", log: "l" },
      { platform: "Palm", appVersion: "1", system: "s", network: "n", log: "l" },
      "phone",
    ]);
  return v;
}
const parsedFeedback: any[] = [];
for (let i = 0; i < 700; i++) {
  const input = JSON.parse(JSON.stringify(feedbackInput()));
  parsedFeedback.push({ input: plain(input), out: plain(parseFeedback(input)) });
}
const notes = {
  recentErrors: sourceText("status.agent.feedbackRecentErrors"),
  sameAs: (issue: number) => sourceText("status.agent.feedbackSameAs", { issue: String(issue) }),
};
const previews = parsedFeedback
  .filter((c) => c.out)
  .slice(0, 150)
  .map((c) => ({ feedback: c.out, out: feedbackPreview(c.out, notes) }));
const forms: any[] = [];
for (let i = 0; i < 200; i++) {
  const facts: any = {
    platform: pick(["macOS", "Windows", "Linux"]),
    ...(chance(0.6) ? { version: pick(["1.2.3", ""]) } : {}),
    ...(chance(0.6) ? { os: pick(["macOS 15 (arm64)", "Linux & co"]) } : {}),
    ...(chance(0.3) ? { builtFromSource: pick([true, false]) } : {}),
    ...(chance(0.4) ? { host: pick(["Desktop app", "Server", "Hosted server"]) } : {}),
  };
  const details: any = {
    ...(chance(0.8) ? { title: pick(["Crash", "", "a&b=c", "日本 😀"]) } : {}),
    ...(chance(0.7) ? { description: pick(["What + why", "", "line\nbreak"]) } : {}),
    ...(chance(0.5) ? { reproduction: pick(["1. go", ""]) } : {}),
    ...(chance(0.3) ? { area: "Browser" } : {}),
    ...(chance(0.3) ? { severity: "Data loss" } : {}),
    ...(chance(0.4) ? { provider: pick(["codex", "claude", "acp", "unknown"]) } : {}),
    ...(chance(0.3) ? { providerVersion: pick(["0.1", ""]) } : {}),
  };
  const phone = chance(0.5) ? { platform: "iOS", appVersion: "1.0 (2)", system: "iOS 18.1", network: "Wi-Fi, VPN" } : null;
  const feature: any = {
    ...(chance(0.8) ? { title: details.title ?? "Idea" } : {}),
    ...(chance(0.4) ? { type: "New feature" } : {}),
    ...(chance(0.5) ? { problem: pick(["p", ""]) } : {}),
    ...(chance(0.5) ? { proposal: pick(["do x", ""]) } : {}),
  };
  forms.push({
    facts,
    details,
    phone,
    feature,
    bug: bugReportFormUrl(facts, details),
    mobile: mobileBugReportFormUrl(details, phone, facts),
    idea: featureRequestFormUrl(feature),
  });
}
const providerFacts = ["codex", "claude", "acp", "custom", "ollama", "pi"].flatMap((provider) =>
  ["", "1.0", " 2 "].map((version) => ({ provider, version, out: bugReportProviderFacts(provider as any, version) })),
);

// ---------------------------------------------------------------- the router scenarios
let fx: any[] = [];
const log = (name: string, value: any) => fx.push([name, plain(value)]);

function strict(name: string, impl: Record<string, any>): any {
  return new Proxy(impl, {
    get(target, key) {
      if (key in target) return (target as any)[key];
      if (typeof key === "symbol" || key === "then" || key === "toJSON") return undefined;
      throw new Error(`fake ${name}.${String(key)} is missing`);
    },
  });
}
const connectedDefault = { toolCount: 1, error: null, tools: ["t"], needs: null };
const fail = (message: string) => new ToolOperationFailed({ cause: new Error(message) });
const scrub = (t: string) => t.replace(/mcp-secret-\d+/g, "[mcp]");

function features(state: any) {
  const off: string[] = state.featuresOff ?? [];
  return Object.fromEntries(ADVANCED_FEATURE_IDS.map((id) => [id, !off.includes(id)]));
}

function makeRouter(state: any) {
  const agentId = state.sender === undefined ? "agent-1" : state.sender;
  const agent = { id: "agent-1", provider: "codex", model: "gpt-5", reasoningEffort: "high", ...(state.agent ?? {}) };
  const approvals: string[] = [...(state.approvals ?? ["accept"])];
  const snapshot = () => ({ messages: plain(state.snapshotMessages ?? []), activeTurnId: null, revision: 1, threadId: "thread-1" });
  const deliveries = () =>
    state.requestedByPerson === false ? [] : [{ delivery: { id: "d1", messageId: "m1", sender: { kind: "user" } } }];
  const m = state.messaging ?? {};
  const link = m.link ? { linkId: "link-1", agentId: "agent-1", connectionId: "c1", isDirect: false, ...m.link } : null;
  const mailbox = strict("mailbox", {
    findDeliveriesByTurn: () => deliveries(),
    senderMember: () => (state.memberId ? { id: state.memberId } : undefined),
    turnServesExternalChat: () => m.servesExternal === true,
    requesterIds: () => [],
    openTeammateRequestIds: () => [],
  });
  const conversation = strict("conversation", {
    agentForThread: (threadId: string) => (threadId === "thread-1" ? agentId : null),
    publicThreadId: (_a: string, threadId: string) => (state.publicThread ?? threadId),
    ensureSnapshot: () => snapshot(),
    snapshotWithTurn: () => snapshot(),
    snapshot: () => snapshot(),
    isExecutionThread: () => false,
    setSnapshot: () => {},
    publishConversation: () => {},
    historyScope: () => null,
  });
  const store = strict("store", {
    list: () => [agent],
    agentDefaults: () => ({}),
    database: strict("database", {
      persistConversationChanges: (input: any) => {
        const message = input.changedMessages[0];
        log("card", {
          agentId: input.agentId,
          threadId: input.threadId,
          turnId: message.turnId,
          itemType: message.itemType,
          text: message.text,
          eventType: input.eventType,
          detail: input.detail,
        });
        return 2;
      },
    }),
  });
  const attention = strict("attention", {
    cancelRequest: () => {},
    awaitToolApproval: (_c: any, _r: any, approval: any, options: any) => {
      const { requestId, ...rest } = approval;
      log("approval", { approval: rest, options: { alwaysAsk: options?.alwaysAsk === true, ownerOnly: options?.ownerOnly === true } });
      const decision = approvals.shift() ?? "cancel";
      return decision === "fail" ? Effect.fail(fail("The approval failed.")) : Effect.succeed(decision);
    },
    awaitPhoneFeedbackApproval: (_c: any, _r: any, approval: any) => {
      const { requestId, ...rest } = approval;
      log("phoneApproval", rest);
      return Effect.succeed(state.phoneAnswer ?? { decision: "cancel" });
    },
  });
  const channels = strict("channels", {
    store: strict("channels.store", {
      channelForThread: () => state.channel ?? null,
      ids: () => [],
      exists: () => false,
    }),
    hooks: { remotePerson: (id: string) => (state.remotePeople ?? []).includes(id) },
    localRequestHolds: (_c: string, _a: string, _t: string, token: string) => {
      log("localRequestHolds", token);
      return (state.heldTokens ?? []).includes(token) ? Effect.succeed(true) : Effect.succeed(false);
    },
  });
  const messaging = new MessagingThreads({} as any, mailbox, {} as any);
  Object.defineProperty(messaging, "store", {
    value: strict("messaging.store", {
      linkForThread: () => link,
      connections: () => m.connections ?? [],
      linkByKey: () => (m.linkByKey ? {} : null),
      pings: () => Array.from({ length: m.pingCount ?? 0 }, () => ({})),
      savePings: (input: any) => {
        log("savePings", input);
        if (m.savePingsFails) throw new Error("disk full");
      },
    }),
  });
  Object.defineProperty(messaging, "memories", {
    value: strict("messaging.memories", {
      saveFromTool: (connectionId: string, input: any) => {
        log("saveMemory", { connectionId, ...input });
        if (m.saveFails) throw new Error(m.saveFails);
        return { id: "mem-9" };
      },
      count: () => 3,
      limit: () => 50,
      delete: (connectionId: string, memoryId: string) => {
        log("deleteMemory", { connectionId, memoryId });
        return m.deleted !== false;
      },
    }),
  });
  if (m.outbound !== false)
    messaging.setOutbound({
      keysUnreadable: () => false,
      places: (connectionId: string) => {
        log("places", connectionId);
        return m.places === "hang" ? Effect.never : Effect.succeed(m.places ?? { places: [{ id: "C1", name: "general" }] });
      },
      history: (connectionId: string, placeId: string, limit: number, filter: any) => {
        log("outboundHistory", { connectionId, placeId, limit, filter });
        return Effect.succeed(m.history ?? { error: "no history" });
      },
      post: (connectionId: string, target: any, markdown: string, files: any[], embeds?: any[]) => {
        log("post", { connectionId, place: target.platformChannelId, replyTo: target.replyThreadId, markdown, files, embeds: embeds ?? [] });
        return Effect.succeed(m.post ?? { posted: true, messageId: "M1" });
      },
    } as any);
  if (m.historySource !== undefined)
    messaging.setHistorySource((l: any, scope: string, limit: number, filter: any) => {
      log("linkHistory", { linkId: l.linkId, scope, limit, filter });
      const source = m.historySource;
      if (source === "fail") return Effect.fail({ cause: new Error("x") } as any);
      return Effect.succeed(source);
    });
  const f = state.feedback ?? {};
  const feedback = f.service
    ? {
        signedIn: () => f.signedIn !== false,
        similar: (title: string) => {
          log("similar", title);
          return Effect.succeed(f.similar ?? []);
        },
        send: (report: any) => {
          log("send", report);
          return f.send?.fail ? Effect.fail(fail(f.send.fail)) : Effect.succeed(f.send ?? { status: "sent", url: "https://github.com/ibrahimbisen/CodeBot/issues/12", number: 12, comment: false });
        },
        withdraw: (number: number) => {
          log("withdraw", number);
          return f.withdraw?.fail ? Effect.fail(fail(f.withdraw.fail)) : Effect.succeed(f.withdraw ?? { status: "withdrawn" });
        },
      }
    : null;
  const feedbackWithdrawal =
    f.withdrawal === false
      ? undefined
      : {
          withdraw: (agentId: string, threadId: string, number: number) =>
            Effect.gen(function* () {
              if (!feedback) return { status: "signedOut" };
              const result: any = yield* feedback.withdraw(number);
              if (result.status === "withdrawn") log("markWithdrawn", { agentId, threadId, number });
              return result;
            }),
        };
  const x = state.mcp;
  const servers: any[] = plain(x?.list ?? []);
  let created = 0;
  const mcpServers = x
    ? {
        list: () => plain(servers),
        builtIn: () => plain(x.builtIn ?? []),
        signIns: () => plain(x.signIns ?? []),
        signInFailure: (config: any) => x.signInFailures?.[config.id] ?? null,
        save: (config: any) => {
          log("mcp.save", config);
          if (x.saveFails) return Effect.fail(fail(x.saveFails));
          const stored = { ...plain(config), id: config.id || `mcp-new-${++created}` };
          const at = servers.findIndex((candidate) => candidate.id === stored.id);
          if (at >= 0) servers[at] = stored;
          else servers.push(stored);
          return Effect.succeed(undefined);
        },
        setEnabled: (id: string, enabled: boolean) => {
          log("mcp.setEnabled", { id, enabled });
          for (const server of servers) if (server.id === id) server.enabled = enabled;
          return Effect.succeed(undefined);
        },
        remove: (id: string) => {
          log("mcp.remove", id);
          const at = servers.findIndex((candidate) => candidate.id === id);
          if (at >= 0) servers.splice(at, 1);
          return Effect.succeed(undefined);
        },
        inspect: (config: any, tested?: boolean) => {
          log("mcp.inspect", { id: config.id, tested: tested === true });
          const outcome = x.inspect?.[config.id] ?? x.inspect?.["*"] ?? connectedDefault;
          return outcome.fail ? Effect.fail(fail(outcome.fail)) : Effect.succeed(outcome);
        },
        signInOffer: (config: any) => {
          log("mcp.signInOffer", config.id);
          return Effect.succeed(x.offers?.[config.id] ?? x.offers?.["*"] ?? "none");
        },
        redact: (t: string) => scrub(t),
        forAgent: () => plain(x.forAgent ?? servers),
        allowsAgent: (id: string) => !(x.denied ?? []).includes(id),
        callTool: (config: any, name: string, args: any) => {
          log("mcp.callTool", { id: config.id, name, args });
          const answer = x.callAnswer ?? { result: { content: [{ type: "text", text: "ok" }] } };
          return answer.fail ? Effect.fail(fail(answer.fail)) : Effect.succeed(answer);
        },
      }
    : null;
  const hooks = strict("hooks", {
    redactMcp: (t: string) => scrub(t),
    redactMcpForAgent: (t: string) => scrub(t),
    emitError: () => {},
    providerVersion: () => state.providerVersion ?? null,
    listAgents: () => [agent],
    turnUnfinished: () => false,
    startedTask: () => {},
    searchWeb: (_agent: string, query: string) => {
      log("searchWeb", query);
      const w = state.web ?? {};
      return w.searchFails ? Effect.fail(fail(w.searchFails)) : Effect.succeed(w.answer ?? `results for ${query}`);
    },
  });
  const nothing = () => Effect.succeed(null);
  const v = state.video;
  const videoReader =
    v === undefined
      ? null
      : {
          read: (input: any) => {
            log("readVideo", input);
            if (v.reason) return Effect.fail({ _tag: "VideoReadFailed", reason: v.reason } as any);
            return Effect.succeed(v.reading);
          },
        };
  return new CodeBotToolRouter({
    store,
    mailbox,
    mailboxSync: strict("mailboxSync", {}),
    conversation,
    attention,
    browser: strict("browser", {}),
    browserUploads: strict("browserUploads", {}),
    attachments: strict("attachments", {
      openSources: (_agent: string, paths: string[]) => {
        log("openFiles", paths);
        if (m.openFails) return Effect.fail({ _tag: "AttachmentOperationError", cause: new Error(m.openFails) } as any);
        return Effect.succeed(paths.map((path) => ({ path, handle: { stat: async () => ({ size: m.fileSize ?? 10 }), close: async () => {} } })));
      },
    }),
    channels,
    messaging,
    routines: strict("routines", { handleTool: nothing, listFor: () => [] }),
    memories: strict("memories", { handleTool: () => null }),
    waits: strict("waits", { handleTool: () => null }),
    tasks: strict("tasks", {
      handleTool: nothing,
      taskForThread: () => null,
      isPersonThread: () => true,
      isRoutineThread: () => false,
      isSideThread: () => false,
      recent: () => [],
    }),
    messagePins: strict("messagePins", {}),
    drain: strict("drain", {}),
    tables: null,
    sidebarLayout: null,
    libraryFolders: null,
    videoReader,
    mcpServers,
    mcpServerOwners: {
      added: (id: string, personId: string) => {
        log("owners.added", { id, personId });
        return Effect.void;
      },
      removed: (id: string) => {
        log("owners.removed", id);
        return Effect.void;
      },
    } as any,
    feedbackFacts: f.facts ?? null,
    feedback: feedback as any,
    feedbackWithdrawal: feedbackWithdrawal as any,
    hooks,
  } as any);
}

async function runScenario(name: string, state: any, tool: string, args: any, extra: any = {}) {
  fx = [];
  configureAdvancedFeatureGate(() => features(state) as any);
  const router = makeRouter(state);
  const responses: any[] = [];
  const client: any = {
    provider: state.provider ?? "codex",
    running: true,
    respond: (_id: any, result: any) => responses.push({ result: plain(result) }),
    respondError: (_id: any, error: any) => responses.push({ error: plain(error) }),
  };
  if (state.relay) {
    client.relaysMcpServer = () => state.relay.relays === true;
    client.callRelayedMcpTool = (_t: string, config: any, toolName: string, a: any) => {
      log("relayCall", { id: config.id, tool: toolName, args: a });
      return Effect.succeed(state.relay.answer ?? null);
    };
  }
  // `extra.then`: more calls on the same router, after the first one (the router keeps state between calls).
  for (const next of [{ tool, arguments: args }, ...(extra.then ?? [])]) {
    const request = {
      id: 7,
      method: "item/tool/call",
      params: { threadId: "thread-1", turnId: "turn-1", callId: "call-1", namespace: "codebot", tool: next.tool, arguments: next.arguments },
      signal: new AbortController().signal,
    };
    const before = responses.length;
    await Effect.runPromise(router.handle(client, request as any).pipe(Effect.catchCause((cause) => Effect.sync(() => responses.push({ crash: String(cause) })))));
    if (responses.length === before) responses.push({ none: true });
  }
  scenarios.push({
    name,
    state: plain(state),
    gate: { features: features(state), browser: false },
    tool,
    arguments: plain(args),
    argumentsMissing: args === undefined,
    responses,
    effects: fx,
    ...extra,
  });
}

const scenarios: any[] = [];
const facts = { platform: "macOS", version: "1.2.3", os: "macOS 15.1 (arm64)", builtFromSource: false, host: "Desktop app" };

// web_search
await runScenario("web search", {}, "web_search", { query: "  rust async  " });
await runScenario("web search without a query", {}, "web_search", {});
await runScenario("web search without arguments", {}, "web_search", undefined);
await runScenario("web search too long", {}, "web_search", { query: "q".repeat(1001) });
await runScenario("web search extra key", {}, "web_search", { query: "a", more: 1 });
await runScenario("web search fails", { web: { searchFails: "The search mcp-secret-1 failed." } }, "web_search", { query: "a" });
await runScenario("web search unknown sender", { sender: null }, "web_search", { query: "a" });
// read_video
const reading = {
  url: "https://v.example/1",
  title: "A video",
  durationSeconds: 61,
  transcript: "hello",
  transcriptNote: "auto mcp-secret-2",
  framesNote: null,
  frames: [{ seconds: 0, imageUrl: "data:image/png;base64,AA" }, { seconds: 30, imageUrl: "data:image/png;base64,BB" }],
};
await runScenario("read video", { video: { reading } }, "read_video", { url: " https://v.example/1 ", frames: 2 });
await runScenario("read video default frames", { video: { reading: { ...reading, frames: [] } } }, "read_video", { url: "https://v.example/1" });
await runScenario("read video bad url", { video: { reading } }, "read_video", { url: "ftp://x", frames: 13 });
await runScenario("read video not a url", { video: { reading } }, "read_video", { url: "watch this", frames: 1.5, extra: true });
await runScenario("read video no reader", {}, "read_video", { url: "https://v.example/1" });
await runScenario("read video fails", { video: { reason: "yt-dlp mcp-secret-3 broke" } }, "read_video", { url: "https://v.example/1" });
await runScenario("read video unknown sender", { sender: null, video: { reading } }, "read_video", { url: "https://v.example/1" });

// send_feedback / withdraw_feedback
const fbState = (more: any = {}) => ({ feedback: { service: true, facts, ...more }, providerVersion: "0.9.1" });
const bug = { kind: "bug", title: "  App   crashes  ", text: "It crashed.", details: "Open it.", area: "Browser", severity: "Data loss", surface: "Desktop app" };
await runScenario("feedback not strings", fbState(), "send_feedback", { title: 5, text: "x" });
await runScenario("feedback empty", fbState(), "send_feedback", { title: " ", text: "x" });
await runScenario("feedback no service", { feedback: { facts } }, "send_feedback", bug);
await runScenario("feedback no facts", { feedback: { service: true } }, "send_feedback", { ...bug, kind: "idea", type: "New feature" });
await runScenario("feedback not requested", { ...fbState(), requestedByPerson: false }, "send_feedback", bug);
await runScenario("feedback signed out", fbState({ signedIn: false }), "send_feedback", bug);
await runScenario(
  "feedback similar",
  fbState({ similar: [{ number: 3, title: "Crash", url: "https://github.com/ibrahimbisen/CodeBot/issues/3", summary: "s" }] }),
  "send_feedback",
  bug,
);
await runScenario("feedback sent", fbState(), "send_feedback", { ...bug, same_as: 3, found_by: "agent" });
await runScenario("feedback sent as comment", fbState({ send: { status: "sent", url: "https://github.com/ibrahimbisen/CodeBot/issues/3", number: 3, comment: true } }), "send_feedback", { ...bug, same_as: 3 });
await runScenario("feedback declined", { ...fbState(), approvals: ["decline"] }, "send_feedback", { ...bug, same_as: 3 });
await runScenario("feedback cancelled", { ...fbState(), approvals: ["cancel"] }, "send_feedback", { ...bug, same_as: 3 });
await runScenario("feedback limited", fbState({ send: { status: "limited", daily: true, retryAfterSeconds: 7300 } }), "send_feedback", { ...bug, same_as: 3 });
await runScenario("feedback limited minute", fbState({ send: { status: "limited", daily: false, retryAfterSeconds: null } }), "send_feedback", { ...bug, same_as: 3 });
await runScenario("feedback send fails", fbState({ send: { fail: "network" } }), "send_feedback", { ...bug, same_as: 3 });
await runScenario("feedback sent signed out", fbState({ send: { status: "signedOut" } }), "send_feedback", { ...bug, same_as: 3 });
await runScenario(
  "feedback with recent errors",
  {
    ...fbState(),
    snapshotMessages: [
      { id: "1", createdAt: "2026-06-01T11:30:00.000Z", trace: { steps: [{ failed: true, error: "boom  mcp-secret-4", text: "Run", startedAt: "2026-06-01T11:31:00.000Z" }, { failed: true, error: "cmd", command: "ls" }] } },
      { id: "2", createdAt: "2026-06-01T09:00:00.000Z", trace: { steps: [{ failed: true, error: "old" }] } },
      { id: "3", createdAt: "2026-06-01T11:50:00.000Z", trace: { steps: [{ failed: true, error: "e\n\nline", startedAt: "bad" }, { failed: false, error: "no" }] } },
    ],
  },
  "send_feedback",
  { ...bug, same_as: 3 },
);
await runScenario("feedback idea", fbState(), "send_feedback", { kind: "idea", title: "Dark mode", text: "Add it", details: "Eyes", type: "New feature", same_as: 4 });
await runScenario(
  "feedback phone",
  { ...fbState(), phoneAnswer: { decision: "accept", phone: { platform: "iOS", appVersion: "2.0", system: "iOS 18", network: "Wi-Fi", log: "started" } } },
  "send_feedback",
  { ...bug, surface: "Phone app", same_as: 3 },
);
await runScenario("feedback phone cancelled", { ...fbState(), phoneAnswer: { decision: "cancel" } }, "send_feedback", { ...bug, surface: "Phone app", same_as: 3 });
await runScenario("feedback phone without data", { ...fbState(), phoneAnswer: { decision: "accept" } }, "send_feedback", { ...bug, surface: "Phone app", same_as: 3 });
await runScenario("feedback phone signed out", { ...fbState({ signedIn: false }) }, "send_feedback", { ...bug, surface: "Phone app" });
await runScenario("feedback approval fails", { ...fbState(), approvals: ["fail"] }, "send_feedback", { ...bug, same_as: 3 });
await runScenario("feedback long title", fbState({ signedIn: false }), "send_feedback", { title: "t".repeat(300), text: "x".repeat(1200), details: "  " });
await runScenario("withdraw bad issue", fbState(), "withdraw_feedback", { issue: "3" });
await runScenario("withdraw signed out", fbState({ signedIn: false }), "withdraw_feedback", { issue: 3 });
await runScenario("withdraw no withdrawal", fbState({ withdrawal: false }), "withdraw_feedback", { issue: 3 });
await runScenario("withdraw not requested", { ...fbState(), requestedByPerson: false }, "withdraw_feedback", { issue: 3 });
await runScenario("withdraw", fbState(), "withdraw_feedback", { issue: 3 });
await runScenario("withdraw declined", { ...fbState(), approvals: ["decline"] }, "withdraw_feedback", { issue: 3 });
await runScenario("withdraw cancelled", { ...fbState(), approvals: ["cancel"] }, "withdraw_feedback", { issue: 3 });
for (const status of ["signedOut", "notYours", "unavailable", "moved", "limited"])
  await runScenario(`withdraw ${status}`, fbState({ withdraw: { status, retryAfterSeconds: null } }), "withdraw_feedback", { issue: 3 });
await runScenario("withdraw fails", fbState({ withdraw: { fail: "service down" } }), "withdraw_feedback", { issue: 3 });

// the failures that the router remembers go into a later report
await runScenario("feedback after failures", fbState(), "web_search", { query: "x", extra: 1 }, {
  then: [
    { tool: "messaging_post", arguments: { connection: "zz", place: "C1", text: "x" } },
    { tool: "read_video", arguments: { url: "ftp://x" } },
    { tool: "send_feedback", arguments: { ...bug, same_as: 9 } },
  ],
});

// messaging
const connections = [
  { connectionId: "c1", platform: "slack", workspaceName: "Acme", enabled: true },
  { connectionId: "c2", platform: "discord", workspaceName: "Guild", enabled: false },
  { connectionId: "c3", platform: "whatsapp", workspaceName: "Fam", enabled: true },
];
const history = {
  platform: "slack",
  place: "general",
  note: "Slack shows 90 days.",
  messages: [
    { id: "1", authorName: "Ann", text: "hi", sentAt: "2026-01-01T00:00:00.000Z" },
    { id: "2", authorName: "Bob", text: "file", sentAt: "2026-01-01T00:01:00.000Z", files: [{ name: "a.png", path: "/tmp/a.png" }] },
  ],
};
const ms = (more: any) => ({ messaging: { connections, ...more } });
await runScenario("list connections", ms({}), "messaging_list_places", {});
await runScenario("list places", ms({}), "messaging_list_places", { connection: "c1" });
await runScenario("list places disabled", ms({}), "messaging_list_places", { connection: "c2" });
await runScenario("list places not running", ms({ outbound: false }), "messaging_list_places", { connection: "c1" });
await runScenario("list places error", ms({ places: { error: "The bot was removed." } }), "messaging_list_places", { connection: "c3" });
await runScenario("list places bad args", ms({}), "messaging_list_places", { connection: 5, x: 1 });
await runScenario("list places feature off", { ...ms({}), featuresOff: ["chatApps"] }, "messaging_list_places", {});
await runScenario("post", ms({}), "messaging_post", { connection: "c1", place: "C1", text: "  Hello  " });
await runScenario("post embeds", ms({}), "messaging_post", { connection: "c1", place: "C1", embeds: [{ title: " T ", url: " https://x.example/\tp ", color: 5, fields: [{ name: "n", value: "v", inline: true }] }] });
await runScenario("post nothing", ms({}), "messaging_post", { connection: "c1", place: "C1" });
await runScenario("post files", ms({}), "messaging_post", { connection: "c3", place: "P", files: ["/w/a.txt", "/w/b.png"] });
await runScenario("post files fail", ms({ openFails: "a.txt is larger than 100 bytes." }), "messaging_post", { connection: "c3", place: "P", files: ["/w/a.txt"] });
await runScenario("post files too large", ms({ fileSize: 1e12 }), "messaging_post", { connection: "c3", place: "P", files: ["/w/a.txt"] });
await runScenario("post error", ms({ post: { error: "The channel is gone.", failure: "refused" } }), "messaging_post", { connection: "c1", place: "C1", text: "x" });
await runScenario("post ping", ms({ post: { posted: true, messageId: "M9", url: "https://slack/x", ping: { userIds: ["U1"], text: "hey @U1" } } }), "messaging_post", { connection: "c1", place: "C1", text: "hey" });
await runScenario("post ping reply", ms({ post: { posted: true, ping: { userIds: ["U1"], text: "x".repeat(5000), platformChannelId: "C9", threadKey: null } } }), "messaging_post", { connection: "c1", place: "C1", replyTo: "171.1", text: "hey" });
await runScenario("post ping kept link", ms({ linkByKey: true, pingCount: 0, post: { posted: true, messageId: "M9", ping: { userIds: ["U1"], text: "t" } } }), "messaging_post", { connection: "c1", place: "C1", text: "hey" });
await runScenario("post ping saved fails", ms({ linkByKey: true, pingCount: 2, savePingsFails: true, post: { posted: true, messageId: "M9", ping: { userIds: [], text: "t" } } }), "messaging_post", { connection: "c1", place: "C1", text: "hey" });
await runScenario("post ping null", ms({ post: { posted: true, messageId: "M9", ping: null } }), "messaging_post", { connection: "c1", place: "C1", text: "hey" });
await runScenario("post unknown connection", ms({}), "messaging_post", { connection: "zz", place: "C1", text: "x" });
await runScenario("history of a place", ms({ history: { history } }), "messaging_history", { connection: "c1", place: "C1", limit: 5, query: " q ", before: "2026-01-02T03:04:05+01:00" });
await runScenario("history of a place error", ms({ history: { error: "Slack limits reads." } }), "messaging_history", { connection: "c1", place: "C1" });
await runScenario("history of a place in an external turn", ms({ servesExternal: true }), "messaging_history", { connection: "c1", place: "C1" });
await runScenario("history of a place with scope", ms({}), "messaging_history", { connection: "c1", place: "C1", scope: "conversation" });
await runScenario("history outside", ms({}), "messaging_history", {});
await runScenario("history of the link", ms({ link: {}, historySource: history }), "messaging_history", { scope: "conversation", limit: 3 });
await runScenario("history of the link no source", ms({ link: {} }), "messaging_history", {});
await runScenario("history of the link not running", ms({ link: {}, historySource: null }), "messaging_history", {});
await runScenario("history of the link fails", ms({ link: {}, historySource: "fail" }), "messaging_history", { before: "2026-01-02T03:04:05.123456Z" });
await runScenario("history of the link bad", ms({ link: {}, historySource: history }), "messaging_history", { scope: "x", connection: null, more: 1 });
await runScenario("history of another agent's link", ms({ link: { agentId: "agent-2" }, servesExternal: true }), "messaging_history", {});
await runScenario("remember", ms({ link: {} }), "messaging_remember", { text: "Ann leads ops", memoryId: "mem-1" });
await runScenario("remember direct", ms({ link: { isDirect: true } }), "messaging_remember", { text: "x" });
await runScenario("remember fails", ms({ link: {}, saveFails: "The workspace has 50 facts." }), "messaging_remember", { text: "x" });
await runScenario("remember bad", ms({ link: {} }), "messaging_remember", { text: "", extra: 1 });
await runScenario("remember outside", ms({}), "messaging_remember", { text: "x" });
await runScenario("forget", ms({ link: {} }), "messaging_forget_memory", { memoryId: "mem-1" });
await runScenario("forget missing", ms({ link: {}, deleted: false }), "messaging_forget_memory", { memoryId: "mem-1" });
await runScenario("unknown messaging tool", ms({ link: {} }), "messaging_other", {});

// MCP server tools
const base = { envPassthrough: [], workingDirectory: "", command: "", args: [], env: [], url: "", headers: [] };
const http = { ...base, id: "s1", name: "Linear", transport: "http", url: "https://mcp.linear.app/sse?team=1", headers: [{ key: "Authorization", value: "Bearer mcp-secret-55" }], enabled: true };
const stdio = { ...base, id: "s2", name: "files", transport: "stdio", command: "npx", args: ["-y", "srv"], env: [{ key: "API_KEY", value: "mcp-secret-66" }, { key: "MODE", value: "fast" }], workingDirectory: "/w", enabled: false };
const cu = { ...base, id: "codebot-computer-use", name: "computer_use", transport: "stdio", command: "cu", enabled: true };
const gh = { ...base, id: "codebot-github", name: "github", transport: "http", url: "https://api.githubcopilot.com/mcp/", enabled: true };
const connected = (tools: string[]) => ({ toolCount: tools.length, error: null, tools, needs: null });
const mc = (more: any = {}) => ({ mcp: { list: [http, stdio], builtIn: [cu, gh], ...more } });
await runScenario("list mcp servers", mc({ signIns: [{ mcpServerId: "s1", signedIn: true }], forAgent: [http] }), "list_mcp_servers", {});
await runScenario("list mcp servers sign in", mc({ signIns: [{ mcpServerId: "s1", signedIn: false, needsSignIn: true }], signInFailures: { s1: "expired mcp-secret-55" } }), "list_mcp_servers", {});
await runScenario("list mcp servers no computer use", { ...mc(), agent: { computerUse: false } }, "list_mcp_servers", {});
await runScenario("list mcp servers extra", mc(), "list_mcp_servers", { all: true });
await runScenario("list mcp servers unknown sender", { ...mc(), sender: null }, "list_mcp_servers", {});
await runScenario("list mcp servers none", {}, "list_mcp_servers", {});
const add = { name: "Notes", transport: "http", url: "https://notes.example/mcp" };
await runScenario("save mcp server", mc({ inspect: { "*": connected(["a", "b"]) } }), "save_mcp_server", add);
await runScenario("save mcp server needs sign in", mc({ inspect: { "*": { toolCount: 0, error: "401", tools: [], needs: "sign_in" } }, offers: { "*": "offered" } }), "save_mcp_server", add);
await runScenario("save mcp server needs key", mc({ inspect: { "*": { toolCount: 0, error: "401 mcp-secret-55", tools: [], needs: "key" } } }), "save_mcp_server", add);
await runScenario("save mcp server error", mc({ inspect: { "*": { toolCount: 0, error: "ECONNREFUSED", tools: [], needs: null } } }), "save_mcp_server", add);
await runScenario("save mcp server probe fails", mc({ inspect: { "*": { fail: "spawn failed mcp-secret-9" } } }), "save_mcp_server", add);
await runScenario("save mcp server stdio", mc(), "save_mcp_server", { name: "git", command: "uvx", args: ["mcp-git"], workingDirectory: "/repo" });
await runScenario("save mcp server declined", { ...mc(), approvals: ["decline"] }, "save_mcp_server", add);
await runScenario("save mcp server bad", mc(), "save_mcp_server", { name: "", transport: "ftp", url: 5 });
await runScenario("save mcp server reserved", mc(), "save_mcp_server", { name: "codebot", transport: "http", url: "https://x.example" });
await runScenario("save mcp server bad url", mc(), "save_mcp_server", { name: "N", transport: "http", url: "notaurl" });
await runScenario("save mcp server headers", mc(), "save_mcp_server", { ...add, headers: [{ name: "X-Key", value: "v" }] });
await runScenario("save mcp server headers not person", { ...mc(), requestedByPerson: false }, "save_mcp_server", { ...add, headers: [{ name: "X-Key", value: "v" }] });
await runScenario("save mcp server headers channel", { ...mc(), channel: "ch1", heldTokens: ["tok"] }, "save_mcp_server", { ...add, headers: [{ name: "Authorization", value: "Bearer tok" }] });
await runScenario("save mcp server headers channel not held", { ...mc(), channel: "ch1", heldTokens: [] }, "save_mcp_server", { ...add, headers: [{ name: "Authorization", value: "Bearer tok" }] });
await runScenario("save mcp server headers stdio", mc(), "save_mcp_server", { name: "git", command: "uvx", headers: [{ name: "X", value: "v" }] });
await runScenario("save mcp server update", mc(), "save_mcp_server", { name: "Linear", url: "https://mcp.linear.app/v2" });
await runScenario("save mcp server update keeps keys", mc(), "save_mcp_server", { name: "linear", headers: [{ name: "X-Team", value: "t" }, { name: "authorization", value: "" }] });
await runScenario("save mcp server update stdio", mc(), "save_mcp_server", { name: "files", args: ["-y", "srv2"], enabled: true });
await runScenario("save mcp server fails", mc({ saveFails: "disk mcp-secret-7" }), "save_mcp_server", add);
await runScenario("save mcp server adder", { ...mc(), memberId: "p1", remotePeople: ["p1"] }, "save_mcp_server", add);
await runScenario("save mcp server built in", mc(), "save_mcp_server", { name: "github", url: "https://x.example" });
await runScenario("test mcp server", mc({ inspect: { s1: connected(["issues"]) } }), "test_mcp_server", { name: "Linear" });
await runScenario("test mcp server sign in", mc({ inspect: { s1: { toolCount: 0, error: "401", tools: [], needs: "sign_in" } }, offers: { s1: "offered" } }), "test_mcp_server", { name: "Linear" });
await runScenario("test mcp server sign in refused", mc({ inspect: { s1: { toolCount: 0, error: "401", tools: [], needs: "sign_in" } }, offers: { s1: "refused" } }), "test_mcp_server", { name: "Linear" });
await runScenario("test mcp server fails", mc({ inspect: { s1: { fail: "timeout mcp-secret-55" } } }), "test_mcp_server", { name: "Linear" });
await runScenario("test mcp server unknown", mc(), "test_mcp_server", { name: "zz" });
await runScenario("test mcp server off", mc(), "test_mcp_server", { name: "files" });
await runScenario("enable mcp server", mc(), "set_mcp_server_enabled", { name: "files", enabled: true });
await runScenario("disable mcp server declined", { ...mc(), approvals: ["decline"] }, "set_mcp_server_enabled", { name: "Linear", enabled: false });
await runScenario("enable mcp server same", mc(), "set_mcp_server_enabled", { name: "Linear", enabled: true });
await runScenario("disable built in", mc(), "set_mcp_server_enabled", { name: "github", enabled: false });
await runScenario("remove mcp server", { ...mc(), approvals: ["accept"] }, "remove_mcp_server", { name: "files" });
await runScenario("remove mcp server bad", mc(), "remove_mcp_server", { id: "s2" });
await runScenario("remove built in", mc(), "remove_mcp_server", { name: "computer_use" });
await runScenario("remove mcp server approval fails", { ...mc(), approvals: ["fail"] }, "remove_mcp_server", { name: "files" });
// the user MCP tool call (antigravity)
const ag = (more: any = {}) => ({ provider: "antigravity", ...mc({ forAgent: [http, cu], ...more }) });
await runScenario("user mcp tool", ag({ callAnswer: { result: { content: [{ type: "text", text: "done mcp-secret-55" }, { type: "image", data: "AAAA", mimeType: "image/png" }], structuredContent: { a: 1 } } } }), "tool_call", { tool: "Linear.list_issues", arguments: { q: "x" } });
await runScenario("user mcp tool provider name", ag(), "tool_call", { name: "codebot_linear.list_issues", arguments: {} });
await runScenario("user mcp tool declined", { ...ag(), approvals: ["decline"] }, "tool_call", { tool: "Linear.list_issues", arguments: {} });
await runScenario("user mcp tool approval fails", { ...ag(), approvals: ["fail"] }, "tool_call", { tool: "Linear.list_issues", arguments: {} });
await runScenario("user mcp tool error", ag({ callAnswer: { error: "denied mcp-secret-55" } }), "tool_call", { tool: "Linear.list_issues", arguments: {} });
await runScenario("user mcp tool fails", ag({ callAnswer: { fail: "socket mcp-secret-55" } }), "tool_call", { tool: "Linear.list_issues", arguments: {} });
await runScenario("user mcp tool bad result", ag({ callAnswer: { result: { content: [{ type: "text" }] } } }), "tool_call", { tool: "Linear.list_issues", arguments: {} });
await runScenario("user mcp tool resources", ag({ callAnswer: { result: { isError: true, content: [{ type: "resource", resource: { uri: "file:///a", text: "t", extra: 1 } }, { type: "resource_link", uri: "file:///b", name: "b", annotations: { audience: ["user"], priority: 0.5 } }, { type: "audio", data: "AAAA", mimeType: "audio/wav" }], _meta: { progressToken: 1 } } } }), "tool_call", { tool: "Linear.list_issues", arguments: {} });
await runScenario("user mcp tool unknown", ag(), "tool_call", { tool: "nope.x", arguments: {} });
await runScenario("user mcp tool other provider", { ...ag(), provider: "codex" }, "tool_call", { tool: "Linear.list_issues", arguments: {} });
await runScenario("user mcp tool computer use not relayed", { ...ag(), relay: { relays: false } }, "tool_call", { tool: "computer_use.click", arguments: {} });
await runScenario("user mcp tool computer use relayed", { ...ag(), relay: { relays: true, answer: { result: { content: [{ type: "text", text: "clicked" }] } } } }, "tool_call", { tool: "computer_use.click", arguments: { x: 1 } });
await runScenario("user mcp tool computer use stopped", { ...ag(), relay: { relays: true } }, "tool_call", { tool: "computer_use.click", arguments: {} });

writeFileSync(
  join(out, "net-tools.json"),
  `${JSON.stringify({ messagingParse, histories, parsedFeedback, previews, forms, providerFacts, scenarios })}\n`,
);
console.log(`messaging ${messagingParse.length}, histories ${histories.length}, feedback ${parsedFeedback.length}, forms ${forms.length}, scenarios ${scenarios.length}`);
for (const s of scenarios) {
  const answer = s.responses[0];
  const textOf = answer?.result?.contentItems?.[0]?.text ?? answer?.error?.message ?? answer?.crash ?? "(no answer)";
  console.log(`${s.name}: ${String(textOf).slice(0, 140)} | ${s.effects.map((e: any) => e[0]).join(",")}`);
}
