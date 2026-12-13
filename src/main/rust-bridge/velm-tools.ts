import { z } from "zod";
import { codeBotToolFailure } from "../../backend/agent/routine-tools";
import { setVelmToolPort, type VelmToolPort, velmToolsAvailable } from "../../backend/agent/velm-tools";
import type { DynamicToolResult } from "../../backend/protocol";
import {
  type RequestOptions,
  RustBridgeBusyError,
  RustBridgeCrashError,
  RustBridgeRpcError,
  RustBridgeTimeoutError,
  RustBridgeUnavailableError,
} from "./client";

/**
 * The agents' Velm tools in the Rust core (crate `codebot-velm-tools`, registered next to `codebot-velm-host`, which
 * runs velmd). `velm:tools.call {tool, arguments}` answers a finished tool result, success or failure, in the shape
 * the CodeBot router returns; `velm:tools.list` answers `{enabled, reason?, tools}` for diagnostics. Main process
 * only: a renderer never calls these.
 */
export const VELM_TOOL_METHODS = {
  list: "velm:tools.list",
  call: "velm:tools.call",
} as const;

/**
 * One call may first wait for velmd to start (up to 25 s), then download its pictures (2 minutes at most, all
 * pictures of the call together) and send them to velmd; 3 minutes covers that with room.
 */
export const VELM_TOOL_TIMEOUT_MS = 180_000;

/**
 * The largest call that can be sent: the core reads frames of 16 MiB at most (`codebot_bridge::protocol::
 * MAX_FRAME_BYTES`), less room for the request around the arguments. A larger frame is refused without its request
 * id, so the call would wait for its time limit; it is refused here instead.
 */
export const VELM_TOOL_CALL_MAX_BYTES = 16 * 1024 * 1024 - 4096;

const METHOD_NOT_FOUND = -32601;

/** The one method of a core connection these tools use (a `RustBridgeClient` is one). */
export interface VelmToolsRpc {
  request(method: string, params?: unknown, options?: RequestOptions): Promise<unknown>;
}

export interface VelmToolsOptions {
  /**
   * Runs before each call and makes sure velmd runs in the app's own folder. In Electron pass
   * `() => velm.api.connectInfo()` from `attachVelm`, which waits until the core has the app's folders
   * (`velm:configure`) and starts velmd there. Without it, a tool call can start velmd before `velm:configure`
   * arrives, in a folder the core guessed.
   */
  readonly prepare?: () => Promise<unknown>;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly platform?: NodeJS.Platform;
}

const contentItem = z.discriminatedUnion("type", [
  z.strictObject({ type: z.literal("inputText"), text: z.string() }),
  z.strictObject({ type: z.literal("inputImage"), imageUrl: z.string().startsWith("data:image/") }),
]);

const toolAnswer = z.strictObject({ success: z.boolean(), contentItems: z.array(contentItem).min(1) });

/** The core's reply as a tool result, or undefined when it has another shape. */
export function velmToolAnswer(reply: unknown): DynamicToolResult | undefined {
  const parsed = toolAnswer.safeParse(reply);
  return parsed.success ? parsed.data : undefined;
}

export const VELM_TOOLS_UNREADABLE =
  "Velm's tools answered in a form this app cannot read. Try again; if it happens again, restart CodeBot.";

const CORE_NOT_RUNNING = "The Rust core is not running, so Velm cannot be reached. Try again in a moment.";

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** What the agent reads when the call did not reach the tool, or its answer did not come back. */
export function velmToolError(error: unknown): string {
  const minutes = VELM_TOOL_TIMEOUT_MS / 60_000;
  if (error instanceof RustBridgeTimeoutError)
    return `Velm did not answer within ${minutes} minutes. If this call changes a board, read the board before you try again: the change may be on it.`;
  if (error instanceof RustBridgeCrashError)
    return "The Rust core stopped during this call. If it changes a board, read the board before you try again: the change may be on it.";
  if (error instanceof RustBridgeUnavailableError) return CORE_NOT_RUNNING;
  if (error instanceof RustBridgeBusyError) return "The Rust core is busy. Try again in a moment.";
  if (error instanceof RustBridgeRpcError && error.code === METHOD_NOT_FOUND)
    return "This Rust core has no Velm tools. Restart CodeBot, so that it starts the core that comes with it.";
  if (error instanceof RustBridgeRpcError) return error.message;
  return `Velm could not be reached (${messageOf(error)}).`;
}

/** What the agent reads when velmd could not be made ready before the call. */
export function velmStartError(error: unknown): string {
  if (error instanceof RustBridgeRpcError)
    return `Velm could not be started (${error.message.trim().replace(/\.$/u, "")}). Open Velm in CodeBot to see why, then try again.`;
  return velmToolError(error);
}

function tooLarge(bytes: number): string {
  const megabytes = (bytes / (1024 * 1024)).toFixed(1);
  return `This call is too large to send to Velm (${megabytes} MB; 16 MB at most). Give big pictures as url or path rather than data, or split the call.`;
}

/** A port that runs each Velm tool in the core given by `rpc` (undefined while there is none). */
export function velmToolPort(rpc: () => VelmToolsRpc | undefined, prepare?: () => Promise<unknown>): VelmToolPort {
  return {
    async call(tool, args) {
      const params = { tool, arguments: args ?? {} };
      const bytes = Buffer.byteLength(JSON.stringify(params), "utf8");
      if (bytes > VELM_TOOL_CALL_MAX_BYTES) return codeBotToolFailure(tooLarge(bytes));
      const client = rpc();
      if (!client) return codeBotToolFailure(CORE_NOT_RUNNING);
      if (prepare) {
        try {
          await prepare();
        } catch (error) {
          return codeBotToolFailure(velmStartError(error));
        }
      }
      try {
        const reply = await client.request(VELM_TOOL_METHODS.call, params, { timeoutMs: VELM_TOOL_TIMEOUT_MS });
        return velmToolAnswer(reply) ?? codeBotToolFailure(VELM_TOOLS_UNREADABLE);
      } catch (error) {
        return codeBotToolFailure(velmToolError(error));
      }
    },
  };
}

/**
 * Main process, once: gives the agents' Velm tools the core, for example
 * `useRustVelmTools(getRustBridge, { prepare: () => velm.api.connectInfo() })`. Does nothing where the tools cannot
 * run. Returns the undo.
 */
export function useRustVelmTools(rpc: () => VelmToolsRpc | undefined, options: VelmToolsOptions = {}): () => void {
  if (!velmToolsAvailable(options.env ?? process.env, options.platform ?? process.platform)) {
    setVelmToolPort(null);
    return () => {};
  }
  setVelmToolPort(velmToolPort(rpc, options.prepare));
  return () => setVelmToolPort(null);
}
