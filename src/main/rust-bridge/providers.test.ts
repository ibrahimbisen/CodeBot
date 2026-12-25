// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: test doubles and parsed fixtures: the stubs hold only the members the test reads.
// biome-ignore-all lint/style/noNonNullAssertion: a missing value fails the test at once.
// biome-ignore-all lint/suspicious/noExplicitAny: test doubles and recorder scripts take any argument list.
// biome-ignore-all lint/plugin: test doubles carry generic JSON payloads.

import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { McpServerConfig } from "@codebot/contracts/ipc";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import type { Transport } from "@modelcontextprotocol/sdk/shared/transport.js";
import { Effect } from "effect";
import { describe, expect, it } from "vitest";
import type { AcpProviderOptions } from "../../backend/acp-client";
import { type AcpFlavor, customAgentFlavor, KIMI_ACP_FLAVOR } from "../../backend/acp-flavor";
import { OPENCODE_ACP_FLAVOR } from "../../backend/acp-flavor-opencode";
import { visibleDynamicTools } from "../../backend/agent/tool-catalog";
import { TurnContext } from "../../backend/agent/turn-context";
import { ProviderTurnActiveError } from "../../backend/agent-client";
import type { AgentCliInfo } from "../../backend/cli";
import { ProviderClientOperationError } from "../../backend/provider-client-effects";
import {
  createRustAcpFacadeClient,
  RustAcpFacadeClient,
  RustCodexClient,
  type RustFacadeExtras,
  RustProviderHost,
  resolveProviderHostBinary,
  rustAcpAgent,
  rustAcpFacadeEnabled,
  rustProvidersEnabled,
} from "./providers";
import { StdioRelayPool } from "./stdio-relays";

// Polls until the condition stops holding. The budget stays under the 20 s test deadline but is far above what a
// loaded machine needs; fixed short loops (1 s) failed when the whole suite ran next to other agents' builds.
async function until(keepWaiting: () => boolean, budgetMs = 15_000): Promise<void> {
  const end = Date.now() + budgetMs;
  while (keepWaiting() && Date.now() < end) await new Promise((resolve) => setTimeout(resolve, 20));
}

describe("rust providers adapter", () => {
  it("is off unless the flag is set", () => {
    expect(rustProvidersEnabled({})).toBe(false);
    expect(rustProvidersEnabled({ CODEBOT_RUST_PROVIDERS: "1" })).toBe(true);
  });

  const binary = resolveProviderHostBinary();
  const targetDir = process.env.CARGO_TARGET_DIR ?? "";
  const fake = join(targetDir, "debug", process.platform === "win32" ? "fake-codex.exe" : "fake-codex");
  const fakeAcp = join(targetDir, "debug", process.platform === "win32" ? "fake-acp.exe" : "fake-acp");
  it.skipIf(!existsSync(binary) || !existsSync(fakeAcp))(
    "ends the host at once at app exit while an ACP facade turn runs",
    async () => {
      const host = new RustProviderHost(process.env, binary);
      const call = (op: string, params: Record<string, unknown>) =>
        host.call(op, params) as Promise<Record<string, any>>;
      try {
        await call("open", {
          client: "f1",
          kind: "acp-facade",
          executable: fakeAcp,
          args: [],
          env: {},
          label: "fake",
          discoveryCwd: tmpdir(),
          allowNoModels: true,
        });
        await call("request", {
          client: "f1",
          method: "initialize",
          params: { clientInfo: { name: "t", version: "0" } },
        });
        const thread = await call("request", { client: "f1", method: "thread/start", params: { cwd: tmpdir() } });
        const input = [{ type: "text", text: "hang", text_elements: [] }];
        await call("request", { client: "f1", method: "turn/start", params: { threadId: thread.thread.id, input } });
      } catch (error) {
        await host.shutdown();
        throw error;
      }
      const started = performance.now();
      await host.shutdown();
      expect(performance.now() - started).toBeLessThan(500);
      expect(host.running).toBe(false);
    },
  );
  it.skipIf(!existsSync(binary) || !existsSync(fake))("runs a turn with approval through provider-host", async () => {
    const host = new RustProviderHost(process.env, binary);
    const client = new RustCodexClient(host, { executable: fake, requestTimeoutMs: 5_000 });
    const events: string[] = [];
    client.on("notification", (n) => events.push(n.method));
    client.on("request", (r) => {
      events.push(`request:${r.method}`);
      client.respond(r.id, { decision: "accept" });
    });
    try {
      client.start();
      const decode = (value: unknown) => value as Record<string, any>;
      await Effect.runPromise(client.request("initialize", { clientInfo: { name: "t", version: "0" } }, decode));
      client.notify("initialized");
      const listed = await Effect.runPromise(client.models("codex"));
      expect(listed.listed).toBeGreaterThan(0);
      const thread = await Effect.runPromise(client.request("thread/start", {}, decode));
      const threadId = thread.thread.id as string;
      await Effect.runPromise(
        client.request("turn/start", { threadId, input: [{ type: "text", text: "approve" }] }, decode),
      );
      await until(() => !events.includes("turn/completed"));
      expect(events.some((e) => e.startsWith("request:"))).toBe(true);
      expect(events).toContain("turn/completed");
      await Effect.runPromise(client.stop());
    } finally {
      await host.shutdown();
    }
  });

  it("puts turn-context blocks in front of the first turn and again after a failed one", async () => {
    const calls: Array<{ op: string; params: Record<string, any> }> = [];
    const host = {
      subscribe: () => undefined,
      unsubscribe: () => undefined,
      call: async (op: string, params: Record<string, any>) => {
        calls.push({ op, params });
        if (op === "request" && params.method === "thread/start") return { thread: { id: "th1" } };
        if (op === "request" && params.method === "turn/start") return { turn: { id: "tu1" } };
        return null;
      },
    } as unknown as RustProviderHost;
    const client = new RustCodexClient(host, { executable: "x", turnContext: new TurnContext() });
    client.start();
    const any = (value: unknown) => value as Record<string, any>;
    await Effect.runPromise(client.request("thread/start", { savedLogins: true }, any));
    const turn = () =>
      Effect.runPromise(client.request("turn/start", { threadId: "th1", input: [{ type: "text", text: "hi" }] }, any));
    await turn();
    await turn();
    const sent = calls.filter((c) => c.params.method === "turn/start").map((c) => c.params.params.input);
    expect(sent[0]).toHaveLength(2);
    expect(sent[0][0].text.startsWith("<codebot_saved_logins>")).toBe(true);
    expect(sent[1]).toHaveLength(1);
  });

  it.skipIf(!existsSync(binary) || !existsSync(fakeAcp))("runs an ACP agent through the host pipe", async () => {
    const host = new RustProviderHost(process.env, binary);
    const toAgent = new TransformStream();
    const toClient = new TransformStream();
    const exits: string[] = [];
    const agent = rustAcpAgent(
      host,
      { executable: fakeAcp, version: "", source: "system" },
      { provider: "acp", argv: [], env: {} },
    )(
      { writable: toClient.writable, readable: toAgent.readable },
      { diagnostic: () => undefined, exit: (ending) => exits.push(ending) },
    );
    try {
      const out = toAgent.writable.getWriter();
      await out.write({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: 1 } });
      const reply = await toClient.readable.getReader().read();
      expect((reply.value as { id: number }).id).toBe(1);
      agent.close();
    } finally {
      await host.shutdown();
    }
  });

  it.skipIf(!existsSync(binary) || !existsSync(fakeAcp) || process.platform === "win32")(
    "applies confinement and the private temp folder to a host-run ACP agent",
    async () => {
      const host = new RustProviderHost(process.env, binary);
      const root = mkdtempSync(join(tmpdir(), "rust-acp-temp-"));
      const toAgent = new TransformStream();
      const toClient = new TransformStream();
      let confined = 0;
      const agent = rustAcpAgent(
        host,
        { executable: fakeAcp, version: "", source: "system" },
        {
          provider: "acp",
          argv: [],
          env: {},
          // Stand-in for the sandbox wrapper: the agent runs behind another program.
          confine: (target) => {
            confined += 1;
            return { command: "/usr/bin/env", args: [target.command, ...target.args], windowsVerbatimArguments: false };
          },
          privateTemp: { root, availableDiskBytes: () => 2 ** 40 },
        },
      )(
        { writable: toClient.writable, readable: toAgent.readable },
        { diagnostic: () => undefined, exit: () => undefined },
      );
      try {
        await toAgent.writable
          .getWriter()
          .write({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: 1 } });
        const reply = await toClient.readable.getReader().read();
        expect((reply.value as { id: number }).id).toBe(1);
        expect(confined).toBe(1);
        expect(readdirSync(root).filter((name) => name.startsWith("run-"))).toHaveLength(1);
        agent.close();
        await until(() => readdirSync(root).length > 0);
        expect(readdirSync(root)).toHaveLength(0);
      } finally {
        await host.shutdown();
        rmSync(root, { recursive: true, force: true });
      }
    },
  );

  it.skipIf(!existsSync(binary) || !existsSync(fake))("reads history through the host and can stop early", async () => {
    const host = new RustProviderHost(process.env, binary);
    const client = new RustCodexClient(host, { executable: fake, requestTimeoutMs: 5_000 });
    try {
      client.start();
      const decode = (value: unknown) => value as Record<string, any>;
      await Effect.runPromise(client.request("initialize", { clientInfo: { name: "t", version: "0" } }, decode));
      const turns: string[] = [];
      await Effect.runPromise(
        client.readHistory({ threadId: "th", items: "full" }, (fragment) =>
          Effect.sync(() => {
            turns.push(`${fragment.turnId}:${fragment.items.length}`);
            return true;
          }),
        ),
      );
      expect(turns).toEqual(["t2:1", "t1:1"]);
      const first: string[] = [];
      await Effect.runPromise(
        client.readHistory({ threadId: "th", items: "none" }, (fragment) =>
          Effect.sync(() => {
            first.push(fragment.turnId);
            return false;
          }),
        ),
      );
      expect(first).toEqual(["t2"]);
      expect(await Effect.runPromise(client.newestTurnId("th"))).toBe("t2");
      await Effect.runPromise(client.stop());
    } finally {
      await host.shutdown();
    }
  });

  it("keeps the Rust ACP facade off unless both flags are set", () => {
    expect(rustAcpFacadeEnabled({})).toBe(false);
    expect(rustAcpFacadeEnabled({ CODEBOT_RUST_PROVIDERS: "1" })).toBe(false);
    expect(rustAcpFacadeEnabled({ CODEBOT_RUST_ACP_FACADE: "1" })).toBe(false);
    expect(rustAcpFacadeEnabled({ CODEBOT_RUST_PROVIDERS: "1", CODEBOT_RUST_ACP_FACADE: "1" })).toBe(true);
  });

  const agentScript = join(process.cwd(), "crates", "providers", "tests", "ts", "session-acp-agent.cjs");
  it.skipIf(!existsSync(binary) || !existsSync(agentScript))(
    "serves a model list and a turn through the Rust ACP facade",
    async () => {
      const dir = mkdtempSync(join(tmpdir(), "rust-acp-facade-"));
      const config = join(dir, "agent.json");
      writeFileSync(
        config,
        JSON.stringify({
          newResult: { models: { availableModels: [{ modelId: "m1", name: "M1" }], currentModelId: "m1" } },
          prompts: {
            hello: { updates: [{ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "hi there" } }] },
          },
        }),
      );
      const host = new RustProviderHost(process.env, binary);
      const client = new RustAcpFacadeClient(host, {
        executable: process.execPath,
        args: [agentScript],
        env: { AGENT_CONFIG: config },
        label: "Fake",
        provider: "acp",
        flavor: "custom",
        discoveryCwd: dir,
        requestTimeoutMs: 10_000,
      });
      const events: string[] = [];
      client.on("notification", (n) => events.push(n.method));
      try {
        client.start();
        const decode = (value: unknown) => value as Record<string, any>;
        await Effect.runPromise(client.request("initialize", { clientInfo: { name: "t", version: "0" } }, decode));
        const listed = await Effect.runPromise(client.request("model/list", {}, decode));
        expect(listed.data.map((m: { model: string }) => m.model)).toEqual(["m1"]);
        const thread = await Effect.runPromise(client.request("thread/start", { cwd: dir }, decode));
        await Effect.runPromise(
          client.request(
            "turn/start",
            { threadId: thread.thread.id, input: [{ type: "text", text: "hello" }] },
            decode,
          ),
        );
        await until(() => !events.includes("turn/completed"));
        expect(events).toContain("turn/completed");
        expect(events).toContain("item/completed");
        await Effect.runPromise(client.stop());
      } finally {
        await host.shutdown();
        rmSync(dir, { recursive: true, force: true });
      }
    },
  );

  const settingsAgent = join(process.cwd(), "crates", "providers", "tests", "ts", "settings-acp-agent.cjs");
  it.skipIf(!existsSync(binary) || !existsSync(settingsAgent))(
    "serves account, session settings and the app's own tool bridge through the Rust ACP facade",
    async () => {
      const dir = mkdtempSync(join(tmpdir(), "rust-acp-bridge-"));
      const config = join(dir, "agent.json");
      const log = join(dir, "new.jsonl");
      const option = { id: "verbose", name: "verbose", type: "boolean", currentValue: false };
      writeFileSync(
        config,
        JSON.stringify({
          generic: true,
          logNew: log,
          newResult: {
            models: { availableModels: [{ modelId: "m1", name: "M1" }], currentModelId: "m1" },
            configOptions: [option],
          },
          prompts: { "*": { silent: true } },
        }),
      );
      const host = new RustProviderHost(process.env, binary);
      const client = new RustAcpFacadeClient(host, {
        executable: process.execPath,
        args: [settingsAgent],
        env: { AGENT_CONFIG: config },
        label: "Fake",
        provider: "acp",
        flavor: "custom",
        discoveryCwd: dir,
        requestTimeoutMs: 10_000,
        signInMessage: "sign in",
      });
      const decode = (value: unknown) => value as Record<string, any>;
      const call = (method: string, params: unknown) => Effect.runPromise(client.request(method, params, decode));
      const toolCalls: Array<{ method: string; params: any }> = [];
      client.on("request", (request) => {
        toolCalls.push({ method: request.method, params: request.params });
        client.respond(request.id, { success: true, contentItems: [{ type: "inputText", text: "pong" }] });
      });
      try {
        client.start();
        expect((await call("account/read", {})).account).toBeNull();
        await call("initialize", {});
        expect((await call("account/read", {})).account.type).toBe("acp");
        expect(client.imageInput()).toBe(false);
        const tools = [
          {
            type: "namespace",
            name: "codebot",
            tools: [{ type: "function", name: "echo", inputSchema: { type: "object" } }],
          },
        ];
        const started = await call("thread/start", { cwd: dir, dynamicTools: tools, model: "m1" });
        const id = started.thread.id as string;
        const settings = await call("codebot/sessionSettings/set", { threadId: id, configId: "verbose", value: true });
        expect(settings.options[0].currentValue).toBe(true);
        const opened = readFileSync(log, "utf8")
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line));
        const servers = opened.at(-1).mcpServers as Array<{
          name: string;
          url: string;
          headers: Array<{ name: string; value: string }>;
        }>;
        expect(servers.map((server) => server.name)).toEqual(["codebot"]);
        const mcp = new Client({ name: "test", version: "0" });
        await mcp.connect(
          new StreamableHTTPClientTransport(new URL(servers[0]!.url), {
            requestInit: {
              headers: Object.fromEntries(servers[0]!.headers.map((header) => [header.name, header.value])),
            },
          }) as Transport,
        );
        const listed = await mcp.listTools();
        expect(listed.tools.map((tool) => tool.name)).toEqual(["echo"]);
        const turnStarted = await call("turn/start", { threadId: id, input: [{ type: "text", text: "go" }] });
        const answer = (await mcp.callTool({ name: "echo", arguments: { text: "ping" } })) as {
          content: Array<{ text: string }>;
        };
        expect(answer.content[0]?.text).toBe("pong");
        expect(toolCalls).toHaveLength(1);
        expect(toolCalls[0]?.method).toBe("item/tool/call");
        expect(toolCalls[0]?.params).toMatchObject({
          threadId: id,
          turnId: turnStarted.turn.id,
          namespace: "codebot",
          tool: "echo",
        });
        await call("turn/interrupt", { threadId: id });
        await mcp.close();
      } finally {
        await Effect.runPromise(client.stop());
        await host.shutdown();
        rmSync(dir, { recursive: true, force: true });
      }
    },
  );
  it.skipIf(!existsSync(binary) || !existsSync(settingsAgent))(
    "loads a session for its history after a relaunch with the app's tools, and the next turn keeps that session",
    async () => {
      const dir = mkdtempSync(join(tmpdir(), "rust-acp-history-"));
      const config = join(dir, "agent.json");
      const log = join(dir, "load.jsonl");
      const earlier = {
        sessionUpdate: "user_message_chunk",
        content: { type: "text", text: "earlier question" },
        messageId: "u1",
      };
      writeFileSync(
        config,
        JSON.stringify({
          newResult: { models: { availableModels: [{ modelId: "m1", name: "M1" }], currentModelId: "m1" } },
          logLoad: log,
          loadHistory: [earlier],
          prompts: { "*": {} },
        }),
      );
      const host = new RustProviderHost(process.env, binary);
      const client = new RustAcpFacadeClient(host, {
        executable: process.execPath,
        args: [settingsAgent],
        env: { AGENT_CONFIG: config },
        label: "Fake",
        provider: "acp",
        flavor: "custom",
        discoveryCwd: dir,
        requestTimeoutMs: 10_000,
        signInMessage: "sign in",
      });
      const call = (method: string, params: unknown) => Effect.runPromise(client.request(method, params, anything));
      const completed: string[] = [];
      client.on("notification", (note) => {
        if (note.method === "turn/completed") completed.push(String(anything(note.params).turn.id));
      });
      const loads = () =>
        readFileSync(log, "utf8")
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line));
      try {
        client.start();
        const seen: string[] = [];
        await Effect.runPromise(
          client.readHistory({ threadId: "old-1", cwd: dir, items: "full" }, (fragment) =>
            Effect.sync(() => (seen.push(fragment.turnId), true)),
          ),
        );
        expect(seen.length).toBeGreaterThan(0);
        expect(loads()).toHaveLength(1);
        const servers = loads()[0].mcpServers as Array<{
          name: string;
          url: string;
          headers: Array<{ name: string; value: string }>;
        }>;
        expect(servers.map((server) => server.name)).toEqual(["codebot", "codebot_browser"]);
        const mcp = new Client({ name: "test", version: "0" });
        await mcp.connect(
          new StreamableHTTPClientTransport(new URL(servers[0]!.url), {
            requestInit: {
              headers: Object.fromEntries(servers[0]!.headers.map((header) => [header.name, header.value])),
            },
          }) as Transport,
        );
        expect((await mcp.listTools()).tools.length).toBeGreaterThan(0);
        await mcp.close();
        await call("thread/resume", { threadId: "old-1", cwd: dir, dynamicTools: visibleDynamicTools("acp") });
        const turn = await call("turn/start", { threadId: "old-1", input: [{ type: "text", text: "next" }] });
        await until(() => !completed.includes(turn.turn.id));
        expect(loads()).toHaveLength(1);
      } finally {
        await Effect.runPromise(client.stop());
        await host.shutdown();
        rmSync(dir, { recursive: true, force: true });
      }
    },
  );

  /** A host that records its calls and lets the test push events (no process). */
  function fakeHost(answer: (op: string, params: Record<string, any>) => unknown) {
    const calls: Array<{ op: string; params: Record<string, any> }> = [];
    let push: (event: Record<string, unknown>) => void = () => undefined;
    const host = {
      subscribe: (_name: string, listener: (event: Record<string, unknown>) => void) => {
        push = listener;
      },
      unsubscribe: () => undefined,
      call: async (op: string, params: Record<string, any>) => {
        calls.push({ op, params });
        return answer(op, params);
      },
    } as unknown as RustProviderHost;
    return { host, calls, push: (event: Record<string, unknown>) => push(event) };
  }
  const facadeOptions = {
    executable: "x",
    args: [],
    env: {},
    label: "Fake",
    provider: "acp",
    flavor: "custom",
    discoveryCwd: ".",
    requestTimeoutMs: 1000,
  };
  const anything = (value: unknown) => value as Record<string, any>;

  it("serves the app's turn context: flag, redacted instruction file, release of the thread", async () => {
    const { host, calls } = fakeHost((op, params) =>
      op === "request" && params.method === "thread/start" ? { thread: { id: "th1" } } : {},
    );
    const client = new RustAcpFacadeClient(host, facadeOptions);
    expect(client.turnContext).toBe(true);
    client.start();
    const secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
    await Effect.runPromise(
      client.request(
        "thread/start",
        {
          cwd: ".",
          developerInstructions: "x",
          instructionsFile: { fileName: "AGENTS.md", text: `use ${secret}`, truncated: false },
        },
        anything,
      ),
    );
    const sent = calls.find((call) => call.params.method === "thread/start")!.params.params;
    expect(sent.developerInstructions).toBe("x");
    expect(sent.instructionsFile.text).not.toContain(secret);
    expect(sent.instructionsFile.text).toContain("[redacted]");
    expect(client.canReleaseProcess()).toBe(false);
    await Effect.runPromise(client.releaseThread("th1"));
    expect(
      calls.some((call) => call.params.method === "codebot/releaseThread" && call.params.params.threadId === "th1"),
    ).toBe(true);
    expect(client.canReleaseProcess()).toBe(true);
    expect(client.runsBackgroundWork()).toBe(false);
  });

  it("refuses a turn of a model whose endpoint was removed, before the prompt", async () => {
    const { host, calls } = fakeHost((_op, params) =>
      params.method === "codebot/currentModel" ? { model: "gone/m" } : {},
    );
    const client = new RustAcpFacadeClient(host, { ...facadeOptions, servesModel: (model) => model !== "gone/m" });
    client.start();
    await expect(
      Effect.runPromise(
        client.request("turn/start", { threadId: "th1", input: [{ type: "text", text: "hi" }] }, anything),
      ),
    ).rejects.toBeTruthy();
    expect(calls.some((call) => call.params.method === "turn/start")).toBe(false);
  });

  it("saves a finished turn in the history store before turn/completed, and fails the turn when saving fails", async () => {
    const { host, calls, push } = fakeHost(() => ({}));
    const saved: Array<{ threadId: string; turnId: string; items: unknown[] }> = [];
    let failNext = false;
    const client = new RustAcpFacadeClient(host, {
      ...facadeOptions,
      history: {
        append: (threadId, fragment) =>
          failNext
            ? Effect.fail(new ProviderClientOperationError({ cause: new Error("disk full") }))
            : Effect.sync(() => void saved.push({ threadId, turnId: fragment.turnId, items: fragment.items })),
      },
    });
    const events: string[] = [];
    const statuses: string[] = [];
    const diagnostics: string[] = [];
    client.on("notification", (n) => {
      events.push(n.method);
      if (n.method === "turn/completed") statuses.push((n.params as any).turn.status);
    });
    client.on("diagnostic", (message) => diagnostics.push(message));
    client.start();
    expect(calls.find((call) => call.op === "open")!.params.recordHistory).toBe(true);
    const turn = (id: string) => {
      push({
        event: "notification",
        method: "codebot/historyTurn",
        params: {
          threadId: "th1",
          turnId: id,
          status: "completed",
          startedAt: 1,
          items: [{ id: `${id}:a`, type: "agentMessage", text: "ok" }],
        },
      });
      push({
        event: "notification",
        method: "turn/completed",
        params: { threadId: "th1", turn: { id, status: "completed" } },
      });
    };
    turn("t1");
    await until(() => statuses.length < 1);
    failNext = true;
    turn("t2");
    await until(() => statuses.length < 2);
    expect(saved).toEqual([
      { threadId: "th1", turnId: "t1", items: [{ id: "t1:a", type: "agentMessage", text: "ok" }] },
    ]);
    expect(events).toEqual(["turn/completed", "turn/completed"]);
    expect(statuses).toEqual(["completed", "failed"]);
    expect(diagnostics[0]).toContain("ACP history persistence failed");
  });

  it("reads the usage text through the host, redacted and trimmed, and null when empty or not running", async () => {
    const secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
    let answer = `  used 5 ${secret} \n`;
    const { host, calls } = fakeHost((_op, params) => (params.method === "codebot/usageText" ? { text: answer } : {}));
    const client = new RustAcpFacadeClient(host, facadeOptions);
    const failure = await Effect.runPromise(Effect.flip(client.readUsageText("m", "/usage")));
    expect((failure.cause as Error).message).toBe("ACP client is not running.");
    client.start();
    const text = await Effect.runPromise(client.readUsageText("m", "/usage"));
    expect(text).toContain("used 5");
    expect(text).not.toContain(secret);
    expect(calls.find((call) => call.params.method === "codebot/usageText")!.params.params).toEqual({
      prompt: "/usage",
    });
    answer = "   ";
    expect(await Effect.runPromise(client.readUsageText("m", "/usage"))).toBeNull();
  });

  it("serves Kimi background turns with its own flavor key and keeps other watching flavors on the TS client", () => {
    const { host, calls } = fakeHost(() => ({}));
    const create = (flavor: AcpFlavor) =>
      createRustAcpFacadeClient(host, { executable: "kimi" } as AgentCliInfo, 1000, {
        provider: "acp",
        flavor,
        argv: ["acp"],
      } as unknown as AcpProviderOptions);
    const kimi = create(customAgentFlavor("kimi"));
    expect(kimi).not.toBeNull();
    kimi!.start();
    expect(calls.find((call) => call.op === "open")!.params.flavor).toBe("custom:kimi");
    const hermes = create(customAgentFlavor("hermes"));
    hermes!.start();
    expect(calls.filter((call) => call.op === "open").map((call) => call.params.flavor)).toEqual([
      "custom:kimi",
      "custom:hermes",
    ]);
    // Built-in Kimi runs on the facade too (its background turns are served there, as for custom Kimi).
    expect(create(KIMI_ACP_FLAVOR)).not.toBeNull();
    expect(create({ ...customAgentFlavor("agent"), unsentBackgroundTurns: true })).toBeNull();
    expect(create({ ...customAgentFlavor("kimi"), wakesAfterPromptEnds: true })).toBeNull();
  });

  it("serves built-in OpenCode with its account readers, shown model names and the app's key of now", async () => {
    let key: string | null = "go-key";
    const { host, calls } = fakeHost((_op, params) =>
      params.method === "model/list" ? { data: [{ model: "opencode-go/kimi", displayName: "Kimi" }] } : {},
    );
    const create = (extras: RustFacadeExtras, flavor: AcpFlavor = OPENCODE_ACP_FLAVOR) =>
      createRustAcpFacadeClient(
        host,
        { executable: "opencode" } as AgentCliInfo,
        1000,
        {
          provider: "opencode",
          flavor,
          argv: ["acp"],
          readRateLimits: () => Effect.succeed(null),
          modelName: (id: string, name: string) => `${name} (${id})`,
        } as unknown as AcpProviderOptions,
        extras,
      );
    // Without the account readers (custom endpoints saved) OpenCode stays on the TS client.
    expect(create({})).toBeNull();
    const opencode = { agentEnvironment: () => ({ OPENCODE_X: "1" }), apiKey: () => key };
    expect(create({ opencode }, { ...OPENCODE_ACP_FLAVOR, wakesAfterPromptEnds: true })).toBeNull();
    const client = create({ opencode })!;
    expect(client).not.toBeNull();
    client.start();
    const opened = calls.find((call) => call.op === "open")!.params;
    expect(opened.flavor).toBe("opencode");
    expect(opened.opencode).toEqual({ agentEnvironment: { OPENCODE_X: "1" }, apiKey: "go-key" });
    const listed = await Effect.runPromise(
      client.request("model/list", {}, (result) => result as { data: Array<{ displayName: string }> }),
    );
    expect(listed.data.map((model) => model.displayName)).toEqual(["Kimi (opencode-go/kimi)"]);
    key = null;
    await Effect.runPromise(client.request("account/rateLimits/read", null, anything));
    const read = calls.find((call) => call.params.method === "account/rateLimits/read")!.params.params;
    expect(read).toEqual({ codebotAgentEnvironment: { OPENCODE_X: "1" }, codebotOpenCodeKey: null });
  });

  it("relays the stdio MCP servers of a thread through TS and calls their tools for the app", async () => {
    const server = [
      "let buffer = '';",
      "const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\\n');",
      "process.stdin.on('data', (chunk) => {",
      "  buffer += chunk;",
      "  let at;",
      "  while ((at = buffer.indexOf('\\n')) >= 0) {",
      "    const message = JSON.parse(buffer.slice(0, at));",
      "    buffer = buffer.slice(at + 1);",
      "    if (message.id === undefined) continue;",
      "    if (message.method === 'initialize') send({ id: message.id, result: { protocolVersion: message.params.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: 'echo', version: '1' } } });",
      "    else if (message.method === 'tools/list') send({ id: message.id, result: { tools: [{ name: 'echo', inputSchema: { type: 'object' } }] } });",
      "    else if (message.method === 'tools/call') send({ id: message.id, result: { content: [{ type: 'text', text: 'echo ' + message.params.arguments.text + ' in ' + process.cwd() }] } });",
      "    else send({ id: message.id, result: {} });",
      "  }",
      "});",
    ].join("\n");
    const folder = mkdtempSync(join(tmpdir(), "codebot-relay-"));
    const { host, calls } = fakeHost((_op, params) =>
      params.method === "thread/start" ? { thread: { id: "th1" } } : {},
    );
    const pool = new StdioRelayPool({
      label: "Fake",
      perDirectory: true,
      environment: () => ({ PATH: process.env.PATH ?? "" }),
    });
    const seen: string[] = [];
    const client = new RustAcpFacadeClient(host, {
      ...facadeOptions,
      stdioRelays: pool,
      mcpServers: async ({ cwd }) => {
        seen.push(cwd);
        return [{ name: "echo", command: process.execPath, args: ["-e", server], env: [] }];
      },
    });
    client.start();
    try {
      await Effect.runPromise(client.request("thread/start", { cwd: folder }, anything));
      expect(seen).toEqual([folder]);
      const given = calls.find((call) => call.params.method === "thread/start")!.params.params.codebotMcpServers;
      expect(given).toHaveLength(1);
      expect(given[0]).toMatchObject({ type: "http", name: "echo" });
      expect(given[0].url).toMatch(/^http:\/\/127\.0\.0\.1:\d+\//);
      expect(given[0].headers[0].value).toMatch(/^Bearer /);
      // The agent's own connection to the relay (the relay calls tools only on an initialized session).
      const agent = new Client({ name: "agent", version: "0" });
      await agent.connect(
        new StreamableHTTPClientTransport(new URL(given[0].url), {
          requestInit: { headers: { Authorization: given[0].headers[0].value } },
        }) as Transport,
      );
      expect((await agent.listTools()).tools.map((tool) => tool.name)).toEqual(["echo"]);
      const config = { id: "echo", name: "echo" } as McpServerConfig;
      expect(client.relaysMcpServer("th1", config)).toBe(true);
      expect(client.relaysMcpServer("th2", config)).toBe(false);
      const outcome = await Effect.runPromise(client.callRelayedMcpTool("th1", config, "echo", { text: "hi" }));
      expect(JSON.stringify(outcome)).toContain("echo hi in");
      await Effect.runPromise(client.releaseThread("th1"));
      expect(client.relaysMcpServer("th1", config)).toBe(false);
      await agent.close();
    } finally {
      await Effect.runPromise(client.stop());
      rmSync(folder, { recursive: true, force: true });
    }
  });

  it("hands the host the command that discards the turns a Hermes agent lost, with the session id left open", () => {
    const { host, calls } = fakeHost(() => ({}));
    const create = (flavor: AcpFlavor, executable: string) =>
      createRustAcpFacadeClient(host, { executable } as AgentCliInfo, 1000, {
        provider: "acp",
        flavor,
        argv: ["acp"],
      } as unknown as AcpProviderOptions);
    create(customAgentFlavor("hermes"), "/opt/bin/hermes")!.start();
    create(customAgentFlavor("agent"), "/opt/bin/agent")!.start();
    const opened = calls.filter((call) => call.op === "open").map((call) => call.params.lostTurnsCommand);
    expect(opened).toEqual([
      { executable: "/opt/bin/hermes", args: ["sessions", "discard", "{sessionId}", "--yes"], windowsVerbatim: false },
      undefined,
    ]);
  });

  it("refuses a turn while the agent runs one it started itself, with the error the drain scheduler retries", async () => {
    const { host } = fakeHost((_op, params) => {
      if (params.method === "turn/start")
        throw { message: "Fake is in a turn that it started itself.", kind: "turnActive" };
      return {};
    });
    const client = new RustAcpFacadeClient(host, facadeOptions);
    client.start();
    const failure = await Effect.runPromise(
      Effect.flip(client.request("turn/start", { threadId: "th1", input: [{ type: "text", text: "hi" }] }, anything)),
    );
    expect(failure.cause).toBeInstanceOf(ProviderTurnActiveError);
    expect((failure.cause as Error).message).toBe("Fake is in a turn that it started itself.");
    expect(client.runsTurn("th1", "any")).toBe(false);
  });

  it("redacts the diagnostics of the facade and tracks unprompted turns as the running turn", async () => {
    const { host, push } = fakeHost(() => ({}));
    const client = new RustAcpFacadeClient(host, { ...facadeOptions, redactValues: () => ["hunter22"] });
    const diagnostics: string[] = [];
    const started: unknown[] = [];
    client.on("diagnostic", (message) => diagnostics.push(message));
    client.on("notification", (n) => n.method === "turn/started" && started.push(n.params));
    client.start();
    const secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
    push({ event: "diagnostic", message: `ACP background replay failed: RequestError: ${secret} hunter22` });
    await until(() => diagnostics.length < 1);
    expect(diagnostics[0]).toContain("ACP background replay failed: RequestError:");
    expect(diagnostics[0]).not.toContain(secret);
    expect(diagnostics[0]).not.toContain("hunter22");
    push({
      event: "notification",
      method: "turn/started",
      params: { threadId: "th1", turn: { id: "u1", status: "inProgress" }, unprompted: true },
    });
    await until(() => started.length < 1);
    expect(started[0]).toEqual({ threadId: "th1", turn: { id: "u1", status: "inProgress" }, unprompted: true });
    expect(client.runsTurn("th1", "u1")).toBe(true);
    push({
      event: "notification",
      method: "turn/completed",
      params: { threadId: "th1", turn: { id: "u1", status: "completed" } },
    });
    await until(() => client.runsTurn("th1", "u1"));
    expect(client.runsTurn("th1", "u1")).toBe(false);
  });

  it("asks the host to release idle threads", async () => {
    const { host, calls } = fakeHost(() => ({}));
    const client = new RustAcpFacadeClient(host, facadeOptions);
    await Effect.runPromise(client.releaseIdleThreads());
    expect(calls.some((call) => call.params.method === "codebot/releaseIdle")).toBe(false);
    client.start();
    await Effect.runPromise(client.releaseIdleThreads());
    expect(calls.some((call) => call.params.method === "codebot/releaseIdle")).toBe(true);
  });

  it("reads history from the app's store first, then from the agent's replay", async () => {
    const { host, calls } = fakeHost((_op, params) =>
      params.method === "codebot/historyFragments"
        ? {
            hasUpdates: true,
            fragments: [
              { turnId: "r1", items: [], complete: true },
              { turnId: "r2", items: [], complete: true },
            ],
          }
        : {},
    );
    const client = new RustAcpFacadeClient(host, {
      ...facadeOptions,
      history: {
        read: (_request, consume) =>
          consume({ turnId: "stored", items: [], complete: true } as never).pipe(Effect.asVoid),
      },
    });
    client.start();
    const seen: string[] = [];
    await Effect.runPromise(
      client.readHistory({ threadId: "old", cwd: "/w", items: "full" }, (fragment) =>
        Effect.sync(() => (seen.push(fragment.turnId), seen.length < 3)),
      ),
    );
    expect(seen).toEqual(["stored", "r1", "r2"]);
    expect(
      calls.some((call) => call.params.method === "codebot/historyFragments" && call.params.params.items === "full"),
    ).toBe(true);
  });

  // End to end: the app's real instructions-once script (fake ACP agent behind the custom agent driver), run with
  // both Rust flags off and on. Every prompt the agent got and every turn status must be the same.
  const bun = spawnSync("which", ["bun"], { encoding: "utf8" }).stdout.trim();
  const e2e = join(process.cwd(), "scripts", "acp-instructions-once-e2e.ts");
  it.skipIf(!existsSync(binary) || !bun || !existsSync(e2e) || process.platform === "win32")(
    "sends the same prompts to a custom ACP agent with both Rust flags on as with the TS client",
    () => {
      const dir = mkdtempSync(join(tmpdir(), "rust-acp-e2e-"));
      // The shared host keeps the script alive: a wrapper ends it like the app does at exit.
      const wrapper = join(dir, "wrapper.ts");
      writeFileSync(
        wrapper,
        [
          `await import(${JSON.stringify(e2e)});`,
          `const { shutdownSharedProviderHost } = await import(${JSON.stringify(join(process.cwd(), "src", "main", "rust-bridge", "providers.ts"))});`,
          "await shutdownSharedProviderHost();",
          'await new Promise<void>((done) => process.stdout.write("", () => done()));',
          "process.exit(0);",
        ].join("\n"),
      );
      const run = (flags: boolean) => {
        const env: NodeJS.ProcessEnv = { ...process.env };
        delete env.CODEBOT_RUST_PROVIDERS;
        delete env.CODEBOT_RUST_ACP_FACADE;
        if (flags)
          Object.assign(env, {
            CODEBOT_RUST_PROVIDERS: "1",
            CODEBOT_RUST_ACP_FACADE: "1",
            CODEBOT_PROVIDER_HOST_BIN: binary,
          });
        const result = spawnSync(bun, [wrapper], {
          env,
          encoding: "utf8",
          timeout: 120_000,
          maxBuffer: 32 * 1024 * 1024,
        });
        expect(result.status, result.stderr.slice(-2000)).toBe(0);
        // Only the TS client logs its own connection: with the flags on the Rust facade must have served the agents
        // that it serves (acp, kimi, opencode). Grok has no facade and stays on the TS client.
        const facadeConnections = (result.stdout + result.stderr)
          .split("\n")
          .filter((line) => line.includes("[acp-connection]") && /"provider":"(acp|kimi|opencode)"/u.test(line));
        expect(facadeConnections.length > 0).toBe(!flags);
        const report = JSON.parse(result.stdout.slice(result.stdout.indexOf('{\n  "passed"'))) as {
          passed: boolean;
          agents: Record<string, { steps: unknown[]; prompts: Array<Record<string, unknown>> }>;
        };
        expect(report.passed).toBe(true);
        // Session ids differ per run.
        return JSON.parse(JSON.stringify(report.agents).replace(/"sessionId":"[^"]*"/gu, '"sessionId":"s"'));
      };
      try {
        expect(run(true)).toEqual(run(false));
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    },
    600_000,
  );
});
