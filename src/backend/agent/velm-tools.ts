import { Effect } from "effect";
import { z } from "zod";
import { readRustBridgeFlags } from "../../main/rust-bridge/flags";
import { velmAvailable } from "../../main/rust-bridge/velm";
import type { DynamicToolResult } from "../protocol";
import { codeBotToolFailure } from "./routine-tools";
import velmToolJson from "./velm-tool-definitions.json";

const jsonSchemaObject = z.record(z.string(), z.unknown());

const velmToolDefinition = z.strictObject({
  name: z.string().regex(/^velm_[a-z_]+$/u),
  description: z.string().min(1),
  inputSchema: z.strictObject({
    type: z.literal("object"),
    properties: z.record(z.string(), jsonSchemaObject),
    required: z.array(z.string()).optional(),
    additionalProperties: z.literal(false),
  }),
});

export type VelmToolJson = z.infer<typeof velmToolDefinition>;

export interface VelmToolDefinition {
  readonly name: string;
  readonly description: string;
  readonly shape: Record<string, z.ZodType>;
}

/** Reads the definitions the Rust crate writes; throws on a file of another shape. */
export function readVelmToolDefinitions(json: unknown): VelmToolJson[] {
  return z.array(velmToolDefinition).min(1).parse(json);
}

/**
 * The zod shape the CodeBot catalog advertises for a tool whose JSON Schema is already written: each property's schema
 * rides on `z.unknown()` as metadata, as in `advertisedZodShape`, so `advertisedJsonSchema` gives the same properties
 * back. The arguments are checked by the Rust tool, which words its own errors.
 */
function velmToolShape(inputSchema: VelmToolJson["inputSchema"]): Record<string, z.ZodType> {
  const required = new Set(inputSchema.required ?? []);
  return Object.fromEntries(
    Object.entries(inputSchema.properties).map(([name, property]) => {
      const value = z.unknown().meta(property);
      return [name, required.has(name) ? value : value.optional()];
    }),
  );
}

function parsedDefinitions(): VelmToolJson[] {
  try {
    return readVelmToolDefinitions(velmToolJson);
  } catch {
    // A test pins the file's shape; should it ever fail here, Velm loses its tools and nothing else breaks.
    return [];
  }
}

const DEFINITIONS = parsedDefinitions();

export const VELM_TOOL_DEFINITIONS: readonly VelmToolDefinition[] = DEFINITIONS.map((definition) => ({
  name: definition.name,
  description: definition.description,
  shape: velmToolShape(definition.inputSchema),
}));

export const VELM_TOOL_NAMES: ReadonlySet<string> = new Set(DEFINITIONS.map((definition) => definition.name));

/** Whether this app can run the Velm tools: Velm is on and supported here, and the Rust core that runs velmd is on. */
export function velmToolsAvailable(
  env: Readonly<Record<string, string | undefined>> = process.env,
  platform: NodeJS.Platform = process.platform,
): boolean {
  return velmAvailable(env, platform) && readRustBridgeFlags(env).enabled;
}

/** The definitions to put in the CodeBot catalog: all of them where the tools can run, none elsewhere. */
export function velmToolDefinitions(available: boolean = velmToolsAvailable()): readonly VelmToolDefinition[] {
  return available ? VELM_TOOL_DEFINITIONS : [];
}

/** Runs a Velm tool in the core. */
export interface VelmToolPort {
  /** Never rejects: every failure comes back as a tool answer for the agent. */
  call(tool: string, args: unknown): Promise<DynamicToolResult>;
}

let installed: VelmToolPort | null = null;

/** The main process installs the core's port (`useRustVelmTools`); null removes it. */
export function setVelmToolPort(port: VelmToolPort | null): void {
  installed = port;
}

export const VELM_TOOLS_UNAVAILABLE =
  "Velm is not available in this CodeBot. Its tools need CODEBOT_VELM=1 and the Rust core (CODEBOT_RUST_CORE=1), on macOS or Windows.";

function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

/** Answers a Velm tool call, or null when the tool is not a Velm tool. */
export const handleVelmTool = Effect.fn("VelmTools.handle")(function* (
  tool: string,
  args: unknown,
  port: VelmToolPort | null = installed,
) {
  if (!VELM_TOOL_NAMES.has(tool)) return null;
  if (!port) return codeBotToolFailure(VELM_TOOLS_UNAVAILABLE);
  const answer: DynamicToolResult = yield* Effect.tryPromise({
    try: () => port.call(tool, args ?? {}),
    catch: (cause) => cause,
  }).pipe(
    Effect.catch((cause) => Effect.succeed(codeBotToolFailure(`Velm could not be reached (${errorText(cause)}).`))),
  );
  return answer;
});
