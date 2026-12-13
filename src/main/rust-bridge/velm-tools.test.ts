import { Effect } from "effect";
import { describe, expect, it, vi } from "vitest";
import { z } from "zod";
import { handleVelmTool, setVelmToolPort } from "../../backend/agent/velm-tools";
import type { DynamicToolResult } from "../../backend/protocol";
import {
  RustBridgeBusyError,
  RustBridgeCrashError,
  RustBridgeRpcError,
  RustBridgeTimeoutError,
  RustBridgeUnavailableError,
} from "./client";
import {
  useRustVelmTools,
  VELM_TOOL_CALL_MAX_BYTES,
  VELM_TOOL_METHODS,
  VELM_TOOL_TIMEOUT_MS,
  VELM_TOOLS_UNREADABLE,
  velmStartError,
  velmToolAnswer,
  velmToolError,
  velmToolPort,
} from "./velm-tools";

const answer: DynamicToolResult = {
  success: true,
  contentItems: [{ type: "inputText", text: '{"boards":[]}' }],
};

function errorOf(result: DynamicToolResult | null): string {
  const [first] = result?.contentItems ?? [];
  if (first?.type !== "inputText") throw new Error("no text answer");
  return z.object({ error: z.string() }).parse(JSON.parse(first.text)).error;
}

/** A core whose `request` answers with `reply` (or throws it, when it is an Error). */
function fakeCore(reply: unknown) {
  const request = vi.fn(async (_method: string, _params?: unknown, _options?: { timeoutMs?: number }) => {
    if (reply instanceof Error) throw reply;
    return reply;
  });
  return { request };
}

describe("velm:tools.call", () => {
  it("sends the tool and its arguments with the long time limit", async () => {
    const core = fakeCore(answer);
    const result = await velmToolPort(() => core).call("velm_list_boards", { query: "plan" });
    expect(result).toEqual(answer);
    expect(core.request).toHaveBeenCalledWith(
      VELM_TOOL_METHODS.call,
      { tool: "velm_list_boards", arguments: { query: "plan" } },
      { timeoutMs: VELM_TOOL_TIMEOUT_MS },
    );
    await velmToolPort(() => core).call("velm_list_boards", undefined);
    expect(core.request).toHaveBeenLastCalledWith(
      VELM_TOOL_METHODS.call,
      { tool: "velm_list_boards", arguments: {} },
      { timeoutMs: VELM_TOOL_TIMEOUT_MS },
    );
  });

  it("keeps failures and pictures as the core words them", () => {
    const failure = { success: false, contentItems: [{ type: "inputText", text: '{"error":"No."}' }] };
    expect(velmToolAnswer(failure)).toEqual(failure);
    const picture = {
      success: true,
      contentItems: [
        { type: "inputText", text: "{}" },
        { type: "inputImage", imageUrl: "data:image/png;base64,AAAA" },
      ],
    };
    expect(velmToolAnswer(picture)).toEqual(picture);
  });

  it("refuses an answer of another shape", async () => {
    for (const reply of [
      null,
      { success: true },
      { success: true, contentItems: [] },
      { success: "yes", contentItems: [{ type: "inputText", text: "{}" }] },
      { success: true, contentItems: [{ type: "inputImage", imageUrl: "https://example.com/a.png" }] },
      { success: true, contentItems: [{ type: "inputText", text: "{}", extra: 1 }] },
    ]) {
      expect(velmToolAnswer(reply), JSON.stringify(reply)).toBeUndefined();
      const result = await velmToolPort(() => fakeCore(reply)).call("velm_list_boards", {});
      expect(errorOf(result)).toBe(VELM_TOOLS_UNREADABLE);
    }
  });

  it("words every way the call can fail, and warns when a change may have landed", async () => {
    const cases: [Error, string][] = [
      [new RustBridgeTimeoutError("late"), "read the board before you try again"],
      [new RustBridgeCrashError("gone"), "read the board before you try again"],
      [new RustBridgeUnavailableError("down"), "The Rust core is not running"],
      [new RustBridgeBusyError("busy"), "The Rust core is busy"],
      [new RustBridgeRpcError(-32601, "Method not found"), "This Rust core has no Velm tools"],
      [new RustBridgeRpcError(-32602, "velm:tools.call needs { tool, arguments }."), "velm:tools.call needs"],
      [new Error("boom"), "Velm could not be reached (boom)."],
    ];
    for (const [error, words] of cases) {
      expect(velmToolError(error), error.name).toContain(words);
      const result = await velmToolPort(() => fakeCore(error)).call("velm_add_items", {});
      expect(result.success).toBe(false);
      expect(errorOf(result)).toContain(words);
    }
    expect(velmToolError(new RustBridgeTimeoutError("late"))).toContain("within 3 minutes");
  });

  it("says the core is not running when there is no core", async () => {
    const result = await velmToolPort(() => undefined).call("velm_list_boards", {});
    expect(errorOf(result)).toContain("The Rust core is not running");
  });

  it("refuses a call larger than the core reads, before sending it", async () => {
    const core = fakeCore(answer);
    const data = "A".repeat(VELM_TOOL_CALL_MAX_BYTES);
    const result = await velmToolPort(() => core).call("velm_add_items", {
      board: "b",
      items: [{ type: "image", data }],
    });
    expect(errorOf(result)).toContain("This call is too large to send to Velm (16.0 MB; 16 MB at most)");
    expect(core.request).not.toHaveBeenCalled();
  });

  it("makes velmd ready first when asked, and says why it could not", async () => {
    const core = fakeCore(answer);
    const prepare = vi.fn(async () => ({ url: "http://127.0.0.1:1" }));
    expect(await velmToolPort(() => core, prepare).call("velm_list_boards", {})).toEqual(answer);
    expect(prepare).toHaveBeenCalledTimes(1);

    const failing = vi.fn(async () => {
      throw new RustBridgeRpcError(-32603, "velmd was not found", { reason: "VELMD_NOT_FOUND" });
    });
    const result = await velmToolPort(() => core, failing).call("velm_list_boards", {});
    expect(errorOf(result)).toBe(
      "Velm could not be started (velmd was not found). Open Velm in CodeBot to see why, then try again.",
    );
    expect(velmStartError(new RustBridgeUnavailableError("down"))).toContain("The Rust core is not running");
    expect(core.request).toHaveBeenCalledTimes(1);
  });
});

describe("useRustVelmTools", () => {
  const on = { CODEBOT_VELM: "1", CODEBOT_RUST_CORE: "1" };

  it("gives the agents' Velm tools the core where they can run, and takes it back", async () => {
    const core = fakeCore(answer);
    const prepare = vi.fn(async () => undefined);
    const undo = useRustVelmTools(() => core, { prepare, env: on, platform: "darwin" });
    try {
      expect(await Effect.runPromise(handleVelmTool("velm_list_boards", {}))).toEqual(answer);
      expect(prepare).toHaveBeenCalledTimes(1);
    } finally {
      undo();
    }
    const after = await Effect.runPromise(handleVelmTool("velm_list_boards", {}));
    expect(after?.success).toBe(false);
  });

  it("installs nothing where the tools cannot run", async () => {
    const core = fakeCore(answer);
    setVelmToolPort(null);
    for (const [env, platform] of [
      [{ CODEBOT_RUST_CORE: "1" }, "darwin"],
      [on, "linux"],
      [{ CODEBOT_VELM: "1" }, "win32"],
    ] as const) {
      useRustVelmTools(() => core, { env, platform })();
      const result = await Effect.runPromise(handleVelmTool("velm_list_boards", {}));
      expect(result?.success).toBe(false);
    }
    expect(core.request).not.toHaveBeenCalled();
  });
});
