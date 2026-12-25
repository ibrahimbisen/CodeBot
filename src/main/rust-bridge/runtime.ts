// biome-ignore-all lint/plugin: the sidecar request is generic JSON in and out, like RustBridgeClient.request; the typed wrappers name the shapes the Rust fixtures pin.
import type { RustBridgeClient } from "./client";

const TRUE_VALUES = new Set(["1", "true", "on", "yes"]);

const RUNTIME_PARTS = ["turns", "channels", "data", "tools"] as const;
export type RuntimePart = (typeof RUNTIME_PARTS)[number];

function runtimeParts(env: Readonly<Record<string, string | undefined>>): Set<string> {
  return new Set(
    (env.CODEBOT_RUST_RUNTIME ?? "")
      .split(",")
      .map((part) => part.trim().toLowerCase())
      .filter((part) => part !== ""),
  );
}

export function rustRuntimeParts(env: Readonly<Record<string, string | undefined>> = process.env): Set<RuntimePart> {
  const named = runtimeParts(env);
  return new Set(RUNTIME_PARTS.filter((part) => named.has(part.toLowerCase())));
}

export function rustRuntimeEnabled(env: Readonly<Record<string, string | undefined>> = process.env): boolean {
  const parts = runtimeParts(env);
  return [...parts].some((part) => TRUE_VALUES.has(part)) || rustRuntimeParts(env).size > 0;
}

export function rustRuntimeTurns(env: Readonly<Record<string, string | undefined>> = process.env): boolean {
  return rustRuntimeParts(env).has("turns");
}

export type RuntimeRpc = Pick<RustBridgeClient, "request">;

interface PlanStep {
  text: string;
  status: "pending" | "inProgress" | "completed";
}
interface PlanShape {
  steps: readonly PlanStep[];
}

export interface ConsiderParams {
  agentId: string;
  taskId: string | null;
  deliveryIds: readonly string[];
  plan: PlanShape | null;
  earlierPlan: PlanShape | null;
  answer?: string | undefined;
  finishCheck?: "no" | "allowed" | "only" | undefined;
  nextStep?: boolean | undefined;
}

export interface FailureParams {
  agentId: string;
  taskId: string | null;
  deliveryIds: readonly string[];
  plan: PlanShape | null;
  earlierPlan: PlanShape | null;
}

type ContinuationKind = "plan" | "nextStep" | "finishCheck" | "compaction" | "providerExit";

export type Considered =
  | { kind: ContinuationKind; current: number; limit: number }
  | { kind: "stopped" }
  | { kind: "check"; continuations: number; earlierGaps: string[] }
  | null;
export type AfterFailure = { kind: ContinuationKind; current: number; limit: number } | null;
export type AfterFinishCheck =
  | { kind: ContinuationKind; current: number; limit: number }
  | { kind: "limitReached" }
  | null;

export interface ClientCaps {
  mode: "events" | "request" | "handoff" | "native" | "none";
  compactsOnDemand?: boolean;
}

export interface BudgetReply<Result> {
  result: Result;
  errors: string[];
  views?: Record<string, BudgetView | null>;
}

export interface BudgetView {
  phase: "idle" | "requested" | "running" | "stopping" | null;
  turnId: string | null;
  heldBy: string | null;
  usedTokens: number | null;
  usedPercent: number | null;
  inputCharacters: number;
  generation: number;
}

export interface UsageTokens {
  uncachedInput: number | null;
  cachedInput: number | null;
  cacheCreation: number | null;
  output: number | null;
}

export type UsageAction =
  | { op: "startTurn"; agentId: string; sessionId: string; turnId: string; provider: string; model: string }
  | { op: "reroute"; agentId: string; sessionId: string; turnId: string; model: string }
  | { op: "record"; record: Record<string, unknown> };

export interface InputItem {
  type: string;
  text?: string;
  [key: string]: unknown;
}

export type UsageGateEffect = { h: string; [key: string]: unknown };

export interface TaskToolResponse {
  success: true;
  contentItems: { type: "inputText"; text: string }[];
}

export interface ToolGate {
  readonly features: Readonly<Record<string, boolean>>;
  readonly browser: boolean;
}

export const TOOL_CALL_TIMEOUT_MS = 300_000;

export interface ToolCallInput {
  id: string;
  call: Record<string, unknown>;
  agentId: string | null;
  gate: ToolGate;
  sidebar: boolean;
  tables: boolean;
}

export interface RememberedToolFailure {
  threadId: string;
  tool: string;
  answer: { success: boolean; contentItems: { type: string; text?: string }[] };
}

export type ToolCallReply = (
  | { outcome: "answer"; answer: RememberedToolFailure["answer"] }
  | { outcome: "notHandled" }
  | { outcome: "error"; message: string }
  | { outcome: "cancelled" }
) & { remembered: RememberedToolFailure[]; hostCalls: number };

export interface ToolStats {
  calls: number;
  answered: number;
  notHandled: number;
  errors: number;
  cancelled: number;
  portFailures: number;
  hostCalls: number;
  running: number;
}

export type ConnectionEvent = "lost" | "restarted";

export interface HostCall {
  id: number;
  scope: string;
  ctx: string | null;
  name: string;
  args: unknown[];
}

export type HostScopeHandler = (call: HostCall) => unknown;

interface RunningTurnView {
  agentId: string;
  threadId: string;
  clientId: string;
  startedAt: number;
}

export interface TurnTimingView {
  queueWaitMs: number | null;
  startMs: number | null;
  providerStartMs: number | null;
  firstOutputMs: number | null;
}

export interface TurnProbe {
  running?: Record<string, RunningTurnView> | undefined;
  completing?: string[];
  ended?: string[];
  failed?: [string, string][];
  lastEventAt?: Record<string, number>;
  waiting?: Record<string, { agentId: string; clientId: string; since: number }>;
  timings?: Record<string, TurnTimingView>;
  states?:
    | Record<
        string,
        { turnId: string; running: Record<string, unknown> & { client: { $client: string } } } & Record<string, unknown>
      >
    | undefined;
  subagents?: { agentId: string; turnId: string; running: number; since: number }[];
  processes?: unknown[];
  codexChildren?: Record<string, { agentId: string; threadId: string; turnId: string }>;
  codexChildTurns?: Record<string, { turnId: string; clientId: string }>;
  checks?: string[];
  quietChannel?: string[];
  channelNotes?: Record<string, string[]>;
}

export interface StartedCheck {
  turnId: string;
  agentId: string;
  input: unknown;
}

export type EngineReply<Result = unknown> = (
  | { status: "ok"; result: Result }
  | { status: "unsupported"; reason: string }
  | { status: "failed"; message: string }
) & {
  probe?: TurnProbe | null | undefined;
  probeSeq?: number;
  checks?: StartedCheck[];
  quietFailures?: string[];
  actions?: DrainAction[];
};

type DrainAction =
  | { kind: "settleStaleTurn"; agentId: string; threadId: string; turnId: string; channelLane: string | null }
  | { kind: "recoverOrphans"; agentId: string };

export interface EngineSource {
  id: string;
  provider: string;
  contextCompaction?: string | null;
  compactsOnDemand?: boolean;
  compactsItself?: boolean;
  modelAddressVariable?: string | null;
  hasContextWindow?: boolean;
  wakesAfterBackgroundWork?: boolean;
  wakesAfterLostWork?: boolean;
}

export interface RuntimeEvents {
  onEvent(listener: (event: string, payload: unknown) => void): () => void;
}

export type AttentionMethod =
  | "planApprovalQuestion"
  | "promptQuestions"
  | "promptQuestionsProblem"
  | "validPromptQuestions"
  | "questionPromptText"
  | "promptResolution"
  | "commandText"
  | "elicitationFieldQuestions"
  | "mcpElicitationQuestions"
  | "declinedMcpElicitationText"
  | "codexAppNeedsAutoReview"
  | "mcpToolCallConsent"
  | "mcpElicitationResult"
  | "elicitationValue"
  | "secretElicitationField"
  | "dynamicPromptResult"
  | "detachedPromptResult"
  | "lateAnswerText"
  | "vaultLateAnswerText"
  | "expiredPromptResult"
  | "userMessagePromptResult"
  | "uiBlockPromptResult"
  | "apiKeyPromptResult"
  | "vaultPromptResult"
  | "browserTakeoverLateNotes"
  | "browserTakeoverResult"
  | "browserTakeoverWaitingResult"
  | "browserTakeoverReleasedResult"
  | "browserTakeoverExpiredResult"
  | "browserUserControlResult"
  | "browserTakeoverError"
  | "approvalPermissions"
  | "decodeSharedLocationAnswer"
  | "locationPromptResult"
  | "compactRuntimeQuestion"
  | "compactRuntimeApproval";

export interface TurnsChanged {
  cause: "timer" | "check" | "probe";
  reply?: EngineReply;
  error?: string;
}

export interface DrainChanged {
  cause: "timer";
  reply?: EngineReply;
  error?: string;
}

function isDrainChanged(payload: unknown): payload is DrainChanged {
  return typeof payload === "object" && payload !== null && "cause" in payload && payload.cause === "timer";
}

const TURNS_CHANGED_CAUSES: ReadonlySet<unknown> = new Set(["timer", "check", "probe"]);

function isTurnsChanged(payload: unknown): payload is TurnsChanged {
  return (
    typeof payload === "object" && payload !== null && "cause" in payload && TURNS_CHANGED_CAUSES.has(payload.cause)
  );
}

function hostCallId(payload: unknown): number | null {
  return typeof payload === "object" && payload !== null && "id" in payload && typeof payload.id === "number"
    ? payload.id
    : null;
}

function isHostCall(payload: unknown): payload is HostCall {
  return (
    hostCallId(payload) !== null &&
    typeof payload === "object" &&
    payload !== null &&
    "scope" in payload &&
    typeof payload.scope === "string" &&
    "name" in payload &&
    typeof payload.name === "string" &&
    "args" in payload &&
    Array.isArray(payload.args) &&
    "ctx" in payload &&
    (payload.ctx === null || typeof payload.ctx === "string")
  );
}

export type DrainMethod =
  | "init"
  | "mayDrain"
  | "ownChatHold"
  | "taskHold"
  | "channelTurnLimit"
  | "channelTurnFull"
  | "messagingTurnActive"
  | "awaitsEndpointReload"
  | "scheduleDrain"
  | "scheduleDrains"
  | "retrySlotWaiters"
  | "holdSessionSettings"
  | "holdsSessionSettings"
  | "releaseSessionSettings"
  | "forgetAgent"
  | "drainAgent"
  | "runScheduled"
  | "finishSettlingTurn"
  | "finishRecovery"
  | "markRequeuedAtLimit"
  | "drainCalls"
  | "startDelivery"
  | "endPlanContinuation"
  | "fireTimer"
  | "settleUnconfirmedStart"
  | "providerResumed"
  | "modelForTurn"
  | "hasStartingDeliveries"
  | "stats";

export type ThreadMethod =
  | "addRoutineDigest"
  | "applyPendingRuntimeRefresh"
  | "approvalPolicy"
  | "buildProviderHandoff"
  | "capturedWorkSteps"
  | "closeRoutineThread"
  | "consumePendingHandoff"
  | "deletePendingHandoff"
  | "deleteProviderSessionFiles"
  | "dispose"
  | "dropRefusedProviderSession"
  | "endThreadContext"
  | "ensureThread"
  | "holdRuntimeRefresh"
  | "loadSessionForCompaction"
  | "logRecovery"
  | "mainContextBusy"
  | "mainRunsBackgroundWork"
  | "providerContextBusy"
  | "readWorkSteps"
  | "reconcileProviderSessionFiles"
  | "refreshAgentRuntime"
  | "refreshAllAgentRuntimes"
  | "releaseAgentSessions"
  | "releaseDeletedSession"
  | "releaseIdleSession"
  | "releaseRuntimeRefresh"
  | "requestWithArchivedThreadRecovery"
  | "resumeThread"
  | "retireProviderSession"
  | "rotateProviderSession"
  | "rotatesSession"
  | "runtimeRefreshPending"
  | "saveWorkSteps"
  | "setPendingHandoff"
  | "startProviderThread"
  | "startRoutineThread"
  | "threadParams";

export interface ThreadConfig {
  userDataPath: string;
  sharedRoot: string;
  platform: NodeJS.Platform;
  codexDirectOnlyNamespaces?: readonly string[];
  serverHost?: boolean;
  agentCursorDrawn?: boolean;
  computerUseOnWayland?: boolean;
  computerUseForegroundInput?: boolean;
}

interface ThreadError {
  kind: string;
  message: string;
  [key: string]: unknown;
}

export type ThreadReply<Result = unknown> =
  | (EngineReply<Result> & { status: "ok" | "unsupported" })
  | { status: "failed"; message: string; error: ThreadError; defect: boolean; quietFailures?: string[] };

export interface DataInit {
  userData: string;
  appVersion: string;
}

export interface DataInitResult {
  enabled: boolean;
  path?: string | null;
  reason?: string;
}

export interface DataStatus {
  database: boolean;
  enabled: boolean;
  answered: number;
  passed: number;
  failed: number;
  lastError: string | null;
}

export class RustRuntime {
  readonly #rpc: RuntimeRpc;
  readonly #connectionListeners = new Set<(event: ConnectionEvent) => void>();
  readonly #hostScopes = new Map<string, HostScopeHandler>();
  readonly #turnsChanged = new Set<(payload: TurnsChanged) => void>();
  readonly #drainChanged = new Set<(payload: DrainChanged) => void>();
  #serving = 0;
  #planLimit: number | null = null;
  #dataInit: DataInit | null = null;
  readonly ownsTurns: boolean;
  readonly #parts: ReadonlySet<RuntimePart>;

  constructor(
    rpc: RuntimeRpc,
    events?: RuntimeEvents,
    options: { turns?: boolean; parts?: Iterable<RuntimePart> } = {},
  ) {
    this.#rpc = rpc;
    const parts = new Set<RuntimePart>(options.parts ?? []);
    if (options.turns === true) parts.add("turns");
    this.#parts = events === undefined ? new Set() : parts;
    this.ownsTurns = this.#parts.has("turns");
    events?.onEvent((event, payload) => {
      if (event === "runtime:host.call") void this.#serveHostEvent(payload);
      else if (event === "runtime:turns.changed" && isTurnsChanged(payload))
        for (const listener of [...this.#turnsChanged]) listener(payload);
      else if (event === "runtime:drain.changed" && isDrainChanged(payload))
        for (const listener of [...this.#drainChanged]) listener(payload);
    });
  }

  uses(part: RuntimePart): boolean {
    return this.#parts.has(part);
  }

  get servingHostCalls(): number {
    return this.#serving;
  }

  async #serveHostEvent(payload: unknown): Promise<void> {
    if (isHostCall(payload)) return this.#serveHostCall(payload);
    const id = hostCallId(payload);
    if (id === null) return;
    await this.#rpc
      .request("runtime:host.reply", {
        id,
        error: { message: "The app got a port call without a scope, name or args." },
      })
      .catch(() => undefined);
  }

  async #serveHostCall(call: HostCall): Promise<void> {
    const handler = this.#hostScopes.get(call.scope);
    this.#serving += 1;
    let reply: Record<string, unknown>;
    try {
      if (!handler) throw new Error(`The app has no ports for scope ${call.scope}.`);
      const result = await handler(call);
      reply = { id: call.id, result: result === undefined ? null : result };
    } catch (error) {
      reply = { id: call.id, error: { message: error instanceof Error ? error.message : String(error) } };
    } finally {
      this.#serving -= 1;
    }
    await this.#rpc.request("runtime:host.reply", reply).catch(() => undefined);
  }

  serveHost(scope: string, handler: HostScopeHandler): () => void {
    this.#hostScopes.set(scope, handler);
    return () => {
      if (this.#hostScopes.get(scope) === handler) this.#hostScopes.delete(scope);
    };
  }

  onTurnsChanged(listener: (payload: TurnsChanged) => void): () => void {
    this.#turnsChanged.add(listener);
    return () => this.#turnsChanged.delete(listener);
  }

  onDrainChanged(listener: (payload: DrainChanged) => void): () => void {
    this.#drainChanged.add(listener);
    return () => this.#drainChanged.delete(listener);
  }

  onConnection(listener: (event: ConnectionEvent) => void): () => void {
    this.#connectionListeners.add(listener);
    return () => this.#connectionListeners.delete(listener);
  }

  connectionLost(): void {
    for (const listener of [...this.#connectionListeners]) listener("lost");
  }

  async restarted(): Promise<void> {
    for (const listener of [...this.#connectionListeners]) listener("restarted");
    if (this.#planLimit !== null) await this.plan.init(this.#planLimit);
    if (this.#dataInit !== null) await this.data.init(this.#dataInit);
  }

  async #call<Result>(
    method: string,
    params: Record<string, unknown> = {},
    options?: { timeoutMs?: number },
  ): Promise<Result> {
    return options
      ? await this.#rpc.request<Result>(`runtime:${method}`, params, options)
      : await this.#rpc.request<Result>(`runtime:${method}`, params);
  }

  readonly turns = {
    init: (options: {
      home: string;
      hasCheckFinish: boolean;
      hasStepDetail: boolean;
      nativePlan?: boolean;
      checkPollMs?: number;
      checkDeadlineMs?: number;
    }): Promise<EngineReply<null>> => this.#call("turns.init", { ...options }),
    handleNotification: (input: {
      ctx: string;
      notification: { method: string; params: unknown };
      source: EngineSource;
      now: number;
    }): Promise<EngineReply<null>> => this.#call("turns.handleNotification", { ...input }),
    handleStreamingDelta: (input: {
      ctx: string;
      notification: { method: string; params: unknown };
      now: number;
    }): Promise<EngineReply<null>> => this.#call("turns.handleStreamingDelta", { ...input }),
    deliveriesStarting: (deliveryIds: readonly string[], pickedAt: number, providerStartMs: number | null) =>
      this.#call<EngineReply<null>>("turns.deliveriesStarting", { deliveryIds, pickedAt, providerStartMs }),
    takeTurnTiming: (turnId: string) =>
      this.#call<EngineReply<TurnTimingView | null>>("turns.takeTurnTiming", { turnId }),
    startedTask: (turnId: string) => this.#call<EngineReply<null>>("turns.startedTask", { turnId }),
    trackItem: (itemId: string, turnId: string) => this.#call<EngineReply<null>>("turns.trackItem", { itemId, turnId }),
    forgetEnded: (turnId: string) => this.#call<EngineReply<null>>("turns.forgetEnded", { turnId }),
    markFailedTurn: (ctx: string, agentId: string, turnId: string) =>
      this.#call<EngineReply<null>>("turns.markFailedTurn", { ctx, agentId, turnId }),
    acknowledgeFailedTurn: (ctx: string, agentId: string, turnId: string) =>
      this.#call<EngineReply<null>>("turns.acknowledgeFailedTurn", { ctx, agentId, turnId }),
    interruptTurnsOf: (ctx: string, clientId: string, keepRecoverable: boolean, now: number) =>
      this.#call<EngineReply<null>>("turns.interruptTurnsOf", { ctx, clientId, keepRecoverable, now }),
    settleOrphanedTurn: (input: {
      ctx: string;
      agentId: string;
      threadId: string | null;
      turnId: string;
      terminal: "failed" | "interrupted";
      now: number;
    }) => this.#call<EngineReply<null>>("turns.settleOrphanedTurn", { ...input }),
    forgetAgent: (ctx: string, agentId: string) => this.#call<EngineReply<null>>("turns.forgetAgent", { ctx, agentId }),
    dropTurn: (turnId: string, markEnded: boolean) =>
      this.#call<EngineReply<null>>("turns.dropTurn", { turnId, markEnded }),
    dispose: (ctx: string) => this.#call<EngineReply<null>>("turns.dispose", { ctx }),
    requestNoUpdate: (input: {
      ctx: string;
      agentId: string;
      threadId: string;
      turnId: string;
      channelRun: boolean;
      now: number;
    }) => this.#call<EngineReply<"quiet" | "shown" | "unanswered" | null>>("turns.requestNoUpdate", { ...input }),
    reportRoutineFailure: (input: {
      ctx: string;
      agentId: string;
      turnId: string;
      reason: string;
      channelRun: boolean;
    }) => this.#call<EngineReply<boolean>>("turns.reportRoutineFailure", { ...input }),
    keepChannelTurnAnswers: (turnId: string) =>
      this.#call<EngineReply<null>>("turns.keepChannelTurnAnswers", { turnId }),
    finishCheckDone: (ctx: string, turnId: string, result: unknown, now: number) =>
      this.#call<EngineReply<{ pending: boolean }>>("turns.finishCheckDone", { ctx, turnId, result, now }),
    pollFinishCheck: (ctx: string, turnId: string, now: number) =>
      this.#call<EngineReply<{ pending: boolean }>>("turns.pollFinishCheck", { ctx, turnId, now }),
    fireTimer: (ctx: string, handle: unknown, now: number) =>
      this.#call<EngineReply<null>>("turns.fireTimer", { ctx, handle, now }),
    probe: () => this.#call<EngineReply<null>>("turns.probe"),
    stats: () =>
      this.#call<
        EngineReply<{
          requests: number;
          hostCalls: number;
          failed: number;
          handedOver: Record<string, number>;
          started: boolean;
          timers: number;
          checks: number;
          checksStarted: number;
          checksSkipped: number;
        }>
      >("turns.stats"),
  };

  readonly boot = {
    call: <Result = unknown>(
      method:
        | "setProviderName"
        | "setProjectWorkspace"
        | "recoverPersistedTurns"
        | "orphanDeliveriesOf"
        | "orphanDeliveriesOfAgent"
        | "hasOrphanedOwnChatDelivery"
        | "reconcileUnresolvedDeliveries",
      params: Record<string, unknown>,
    ): Promise<EngineReply<Result>> => this.#call(`boot.${method}`, params),
  };

  readonly threads = {
    init: (config: ThreadConfig): Promise<EngineReply<null>> => this.#call("threads.init", { ...config }),
    call: <Result = unknown>(method: ThreadMethod, params: Record<string, unknown>): Promise<ThreadReply<Result>> =>
      this.#call(`threads.${method}`, params),
    stats: () =>
      this.#call<EngineReply<{ requests: number; failed: number; defects: number; hostCalls: number }>>(
        "threads.stats",
      ),
  };

  readonly data = {
    init: (input: DataInit): Promise<DataInitResult> => {
      this.#dataInit = input;
      return this.#call("data.init", { ...input });
    },
    status: (): Promise<DataStatus> => this.#call("data.status"),
  };

  readonly drain = {
    call: <Result = unknown>(method: DrainMethod, params: Record<string, unknown>): Promise<EngineReply<Result>> =>
      this.#call(`drain.${method}`, params),
  };

  readonly tools = {
    list: (): Promise<{ tools: string[] }> => this.#call("tools.list"),
    call: (input: ToolCallInput): Promise<ToolCallReply> =>
      this.#call("tools.call", { ...input }, { timeoutMs: TOOL_CALL_TIMEOUT_MS }),
    cancel: (id: string): Promise<boolean> => this.#call("tools.cancel", { id }),
    stats: (): Promise<ToolStats> => this.#call("tools.stats"),
  };

  readonly plan = {
    init: (limit: number): Promise<null> => {
      this.#planLimit = limit;
      return this.#call("planContinuation.init", { limit });
    },
    consider: (input: ConsiderParams): Promise<Considered> => this.#call("planContinuation.consider", { ...input }),
    afterFinishCheck: (agentId: string, taskId: string | null, gap: string): Promise<AfterFinishCheck> =>
      this.#call("planContinuation.afterFinishCheck", { agentId, taskId, gap }),
    waitsForCheck: (agentId: string, taskId: string | null): Promise<boolean> =>
      this.#call("planContinuation.waitsForCheck", { agentId, taskId }),
    afterFailedCompaction: (input: FailureParams): Promise<AfterFailure> =>
      this.#call("planContinuation.afterFailedCompaction", { ...input }),
    afterProviderExit: (input: FailureParams): Promise<AfterFailure> =>
      this.#call("planContinuation.afterProviderExit", { ...input }),
    claim: (
      agentId: string,
      taskId: string | null,
      deliveryId: string,
      othersQueued: boolean,
    ): Promise<string | null> => this.#call("planContinuation.claim", { agentId, taskId, deliveryId, othersQueued }),
    cancel: (agentId: string, ...lane: [taskId?: string | null]): Promise<null> =>
      this.#call("planContinuation.cancel", lane.length === 0 ? { agentId } : { agentId, taskId: lane[0] ?? null }),
    dispose: (): Promise<null> => this.#call("planContinuation.dispose"),
  };

  readonly budget = {
    updateBudget: (threadId: string, usedTokens: number | null, contextWindow: number | null) =>
      this.#call<BudgetReply<null> & { phase?: string; pending?: boolean }>("contextBudget.updateBudget", {
        threadId,
        usedTokens,
        contextWindow,
      }),
    observeUsage: (
      threadId: string,
      usage: {
        usedTokens: number;
        windowTokens: number;
        nativeManaged?: boolean;
        autoCompactAt?: number;
        estimated?: boolean;
      },
    ) => this.#call<BudgetReply<null>>("contextBudget.observeUsage", { threadId, ...usage }),
    observeCompaction: (threadId: string, status: "running" | "completed" | "failed", comparison: "context" | "none") =>
      this.#call<BudgetReply<null>>("contextBudget.observeCompaction", { threadId, status, comparison }),
    abandonCompaction: (threadId: string) =>
      this.#call<BudgetReply<null>>("contextBudget.abandonCompaction", { threadId }),
    beginTurn: (threadId: string) => this.#call<BudgetReply<null>>("contextBudget.beginTurn", { threadId }),
    retrying: (threadId: string) => this.#call<BudgetReply<boolean>>("contextBudget.retrying", { threadId }),
    expectInput: (threadId: string, characters: number) =>
      this.#call<BudgetReply<null>>("contextBudget.expectInput", { threadId, characters }),
    repeatsCompaction: (threadId: string) =>
      this.#call<BudgetReply<boolean>>("contextBudget.repeatsCompaction", { threadId }),
    usedPercent: (threadId: string) =>
      this.#call<BudgetReply<number | null>>("contextBudget.usedPercent", { threadId }),
    contextInputCharacters: (threadId: string) =>
      this.#call<BudgetReply<number>>("contextBudget.contextInputCharacters", { threadId }),
    reserve: (args: {
      agentId: string;
      threadId: string;
      manual: boolean;
      turnId: string | null;
      hasReason: boolean;
      client?: ClientCaps;
      rotatesSession: boolean;
    }) => this.#call<BudgetReply<boolean>>("contextBudget.reserve", { ...args }),
    dropReservation: (agentId: string, threadId: string, turnId: string) =>
      this.#call<BudgetReply<null>>("contextBudget.dropReservation", { agentId, threadId, turnId }),
    claimTurn: (agentId: string, threadId: string, turnId: string) =>
      this.#call<BudgetReply<boolean>>("contextBudget.claimTurn", { agentId, threadId, turnId }),
    isCompactionTurn: (threadId: string, turnId: string) =>
      this.#call<BudgetReply<boolean>>("contextBudget.isCompactionTurn", { threadId, turnId }),
    markCompacted: (threadId: string) => this.#call<BudgetReply<null>>("contextBudget.markCompacted", { threadId }),
    finish: (agentId: string, threadId: string, completed: boolean) =>
      this.#call<BudgetReply<null>>("contextBudget.finish", { agentId, threadId, completed }),
    deadlineExpired: (agentId: string, threadId: string) =>
      this.#call<BudgetReply<{ action: "stop"; turnId: string } | { action: "abandon" }>>(
        "contextBudget.deadlineExpired",
        {
          agentId,
          threadId,
        },
      ),
    abandon: (agentId: string, threadId: string) =>
      this.#call<BudgetReply<null>>("contextBudget.abandon", { agentId, threadId }),
    replayUsageWhileCompacting: (threadId: string) =>
      this.#call<BudgetReply<null>>("contextBudget.replayUsageWhileCompacting", { threadId }),
    forgetThread: (threadId: string) => this.#call<BudgetReply<null>>("contextBudget.forgetThread", { threadId }),
    endThread: (threadId: string) => this.#call<BudgetReply<null>>("contextBudget.endThread", { threadId }),
    forgetAgent: (agentId: string) => this.#call<BudgetReply<string[]>>("contextBudget.forgetAgent", { agentId }),
    release: (agentId: string, threadId: string) =>
      this.#call<BudgetReply<null>>("contextBudget.release", { agentId, threadId }),
    countFailure: (threadId: string) => this.#call<BudgetReply<null>>("contextBudget.countFailure", { threadId }),
    rememberUsed: (threadId: string) => this.#call<BudgetReply<null>>("contextBudget.rememberUsed", { threadId }),
    clearHoldTurn: (threadId: string) => this.#call<BudgetReply<null>>("contextBudget.clearHoldTurn", { threadId }),
    rotated: (threadId: string, next: string, compactedTokens: number | null) =>
      this.#call<BudgetReply<null>>("contextBudget.rotated", { threadId, next, compactedTokens }),
    reset: () => this.#call<BudgetReply<null>>("contextBudget.reset", {}),
    heldThreads: (agentId: string) => this.#call<BudgetReply<string[]>>("contextBudget.heldThreads", { agentId }),
    requested: (threadId: string) => this.#call<BudgetReply<boolean>>("contextBudget.requested", { threadId }),
  };

  readonly queues = {
    turnSlotsMayStart: (snapshot: {
      limit: number | null;
      lanes: readonly string[];
      running: readonly string[];
      waiting: readonly string[];
      heads: Readonly<Record<string, { user: boolean; createdAt: string } | null>>;
      lane: string;
    }): Promise<boolean> => this.#call("queues.turnSlotsMayStart", { ...snapshot }),
    steerNoteFor: (provider: string, senderKind: "user" | "agent" | "routine", text: string): Promise<string | null> =>
      this.#call("queues.steerNoteFor", { provider, senderKind, text }),
  };

  readonly waits = {
    wokenPromptText: (waits: readonly { id: string; createdAt: string; note: string; requestText: string }[]) =>
      this.#call<string | null>("waits.wokenPromptText", { waits }),
    wakeForRun: (input: {
      waitId: string | null;
      runTaskId: string | null;
      candidates: readonly {
        id: string;
        wakePending: boolean;
        requestKnown: boolean;
        taskId: string | null;
      }[];
      taskIsSide: Readonly<Record<string, boolean>>;
    }) =>
      this.#call<{ inRun: string[]; inRequestChats: [string | null, string[]][] }>("waits.wakeForRun", { ...input }),
    awaitEventResult: (input: {
      wait: { id: string; routineId: string | null };
      openWaits: number;
      limit: number;
      waits?: readonly unknown[];
      limitError?: string | null;
    }) => this.#call<{ success: boolean; text: string }>("waits.awaitEventResult", { ...input }),
    listResult: (agentId: string, limit: number, waits: readonly unknown[]) =>
      this.#call<{ success: boolean; text: string }>("waits.listResult", { agentId, limit, waits }),
    closeResult: (waitId: string, closed: boolean) =>
      this.#call<{ success: boolean; text: string }>("waits.closeResult", { waitId, closed }),
  };

  readonly tasks = {
    branchTitle: (sourceTitle: string, titles: readonly string[]): Promise<string> =>
      this.#call("tasks.branchTitle", { sourceTitle, titles }),
    taskReportText: (task: { title: string; error: string | null }, status: string, answer: string | null) =>
      this.#call<string>("tasks.taskReportText", { task, status, answer }),
    cutAnswer: (answer: string): Promise<string> => this.#call("tasks.cutAnswer", { answer }),
    taskTitle: (text: string): Promise<string> => this.#call("tasks.taskTitle", { text }),
    startedTaskResult: (task: { taskId: string; title: string }, waiting: readonly string[]) =>
      this.#call<TaskToolResponse>("tasks.startedTaskResult", { task, waiting }),
    messagedTaskResult: (task: { taskId: string; title: string }, running: boolean) =>
      this.#call<TaskToolResponse>("tasks.messagedTaskResult", { task, running }),
    publicHold: (reason: string | null): Promise<string | null> => this.#call("tasks.publicHold", { reason }),
    isStartedTask: (task: { origin: string; routineId: string | null; branch: unknown | null }): Promise<boolean> =>
      this.#call("tasks.isStartedTask", { task }),
    runPages: <M>(messages: readonly M[]): Promise<M[]> => this.#call("tasks.runPages", { messages }),
    branchFiles: <A>(messages: readonly { attachments?: readonly A[]; voiceRecording?: A | null }[]): Promise<A[]> =>
      this.#call("tasks.branchFiles", { messages }),
  };

  readonly usageLimitGate = {
    call: <R = unknown>(name: string, params: Record<string, unknown>) =>
      this.#call<{ effects: UsageGateEffect[]; result: R }>(`usageLimitGate.${name}`, params),
  };

  readonly startRetry = {
    call: <R = unknown>(name: string, params: Record<string, unknown>) =>
      this.#call<{ retries: { deliveryId: string; agentId: string; provider: string }[]; result: R }>(
        `startRetry.${name}`,
        params,
      ),
  };

  readonly quietRuns = {
    call: <R = unknown>(name: string, params: Record<string, unknown>) => this.#call<R>(`quietRuns.${name}`, params),
    settleRoutineTurn: <S>(snapshot: S, turnId: string, noUpdateCalled: boolean, provider?: string) =>
      this.#call<{ result: boolean; snapshot: S }>("quietRuns.settleQuietRoutineTurn", {
        snapshot,
        turnId,
        noUpdateCalled,
        ...(provider === undefined ? {} : { provider }),
      }),
  };

  readonly schemas = {
    compact: <S>(schema: S): Promise<S | null> => this.#call("schemas.compact", { schema }),
    withSchemaTypes: <A extends Record<string, unknown>>(args: A, schema: Record<string, unknown>): Promise<A> =>
      this.#call("schemas.withSchemaTypes", { args, schema }),
    nullStructuredItemPaths: (args: Record<string, unknown>, schema: Record<string, unknown>): Promise<string[]> =>
      this.#call("schemas.nullStructuredItemPaths", { args, schema }),
  };

  readonly toolCatalog = {
    call: <R = unknown>(name: string, params: Record<string, unknown>) => this.#call<R>(`toolCatalog.${name}`, params),
    discoverTools: <R = unknown>(
      gate: ToolGate,
      provider: string,
      params: unknown,
    ): Promise<{ ok: R } | { error: string; names: string[] | null }> =>
      this.#call("toolCatalog.discoverTools", { gate, provider, params }),
    resolveDeferredTool: <R = unknown>(gate: ToolGate, provider: string, params: unknown): Promise<R | null> =>
      this.#call("toolCatalog.resolveDeferredTool", { gate, provider, params }),
  } as const;

  readonly threadItems = {
    call: <R = unknown>(name: string, params: Record<string, unknown>) => this.#call<R>(`threadItems.${name}`, params),
    toolProgressText: (item: unknown, completed: boolean, home: string): Promise<string | null> =>
      this.#call("threadItems.toolProgressText", { item, completed, home }),
    traceStepFacts: <R = unknown>(item: unknown, filePaths: readonly unknown[] = []): Promise<R> =>
      this.#call("threadItems.traceStepFacts", { item, filePaths }),
  } as const;

  readonly conversationOrder = {
    sort: <M = unknown>(messages: readonly M[]): Promise<M[]> => this.#call("conversationOrder.sort", { messages }),
  } as const;

  readonly stepDetails = {
    call: <R = unknown>(name: string, params: Record<string, unknown>) => this.#call<R>(`stepDetails.${name}`, params),
    lineDiff: (before: string, after: string): Promise<string> => this.#call("stepDetails.lineDiff", { before, after }),
    stepDetail: <R = unknown>(
      stepId: string,
      item: unknown,
      activity: string,
      started: unknown,
      filePaths: readonly unknown[] = [],
    ): Promise<R> =>
      this.#call("stepDetails.stepDetail", { stepId, item, activity, started: started ?? null, filePaths }),
  } as const;

  readonly providerErrors = {
    call: <R = unknown>(name: string, params: Record<string, unknown>) =>
      this.#call<R>(`providerErrors.${name}`, params),
    refusedSessionFailure: (provider: string, message: string, contextWindow?: number | null): Promise<string | null> =>
      this.#call("providerErrors.refusedSessionFailure", { provider, message, contextWindow: contextWindow ?? null }),
    isNonActionableCodexWarning: (message: string): Promise<boolean> =>
      this.#call("providerErrors.isNonActionableCodexWarning", { message }),
    classifyFailure: (message: string): Promise<string> => this.#call("providerErrors.classifyFailure", { message }),
  } as const;

  readonly scheduler = {
    queuedRunReason: (hold: string): Promise<string> => this.#call("scheduler.queuedRunReason", { hold }),
    waitWakeKey: (runDeliveryId: string, taskId: string | null): Promise<string> =>
      this.#call("scheduler.waitWakeKey", { runDeliveryId, taskId }),
    skippedRuns: <R = unknown>(scheduledFor: string, missed: { count: number; until?: string }): Promise<R> =>
      this.#call("scheduler.skippedRuns", { scheduledFor, missed }),
    idempotencyKey: (run: { id: string; triggerId?: string | null; scheduledFor: string }): Promise<string> =>
      this.#call("scheduler.idempotencyKey", { run }),
    routineStatusForDelivery: (status: string, error: string | null): Promise<string | null> =>
      this.#call("scheduler.routineStatusForDelivery", { status, error }),
    failedRunReason: (
      error: string | null,
      current: { status: string; error: string | null },
    ): Promise<string | null> => this.#call("scheduler.failedRunReason", { error, current }),
  } as const;

  readonly memory = {
    memoryReviewPrompt: (input: {
      agent: unknown;
      base: unknown;
      messages: readonly unknown[];
      skillInput?: unknown;
      browsing?: readonly unknown[];
    }): Promise<string> =>
      this.#call("memory.memoryReviewPrompt", {
        ...input,
        skillInput: input.skillInput ?? null,
        browsing: input.browsing ?? [],
      }),
    acceptedSuggestion: <R = unknown>(
      suggestion: unknown,
      skills: readonly unknown[],
      canCreate: boolean,
    ): Promise<R | null> =>
      this.#call("memory.acceptedSuggestion", { suggestion: suggestion ?? null, skills, canCreate }),
    chatTranscript: <R = unknown>(agentName: string, messages: readonly unknown[], budget?: number): Promise<R> =>
      this.#call("memory.chatTranscript", { agentName, messages, budget: budget ?? null }),
    workSteps: <R = unknown>(messages: readonly unknown[]): Promise<R> => this.#call("memory.workSteps", { messages }),
  } as const;

  readonly redaction = {
    registerSecretValues: (values: readonly string[], allowShort = false): Promise<null> =>
      this.#call("redaction.registerSecretValues", { values, allowShort }),
    registerPublicValues: (values: readonly string[]): Promise<null> =>
      this.#call("redaction.registerPublicValues", { values }),
    redactText: (text: string): Promise<string> => this.#call("redaction.redactText", { text }),
    redactSecrets: (text: string): Promise<string> => this.#call("redaction.redactSecrets", { text }),
    containsSecret: (text: string): Promise<boolean> => this.#call("redaction.containsSecret", { text }),
    redactPostText: (text: string): Promise<string> => this.#call("redaction.redactPostText", { text }),
    redactValue: <V>(value: V): Promise<V> => this.#call("redaction.redactValue", { value }),
    toSecretSafeValue: <V>(value: V): Promise<V> => this.#call("redaction.toSecretSafeValue", { value }),
  };

  readonly stepLabels = {
    stepLabel: (item: Record<string, unknown>, home: string): Promise<string | null> =>
      this.#call("stepLabels.stepLabel", { item, home }),
  };

  readonly displayReferences = {
    displayMessageReferences: (input: {
      text: string;
      attachments?: readonly { id: string; name: string }[];
      agentNames?: Readonly<Record<string, string>>;
      fileHeadings?: boolean;
      tags?: { tabs?: readonly unknown[]; threads?: readonly unknown[] } | null;
      home?: string;
      windows?: boolean;
    }): Promise<string> => this.#call("displayReferences.displayMessageReferences", { ...input }),
    chatTagReferences: <R = unknown>(text: string): Promise<R[]> =>
      this.#call("displayReferences.chatTagReferences", { text }),
  };

  readonly attention = {
    call: <R = unknown>(method: AttentionMethod, params: Record<string, unknown> = {}): Promise<R> =>
      this.#call(`attention.${method}`, params),
    planApprovalQuestion: <R = unknown>(planText: unknown): Promise<R> =>
      this.#call("attention.planApprovalQuestion", { planText }),
    commandText: (params: unknown): Promise<string | null> => this.#call("attention.commandText", { params }),
    compactRuntimeApproval: <R = unknown>(approval: unknown): Promise<R> =>
      this.#call("attention.compactRuntimeApproval", { approval }),
    compactRuntimeQuestion: <R = unknown>(question: unknown): Promise<R> =>
      this.#call("attention.compactRuntimeQuestion", { question }),
  };

  readonly usage = {
    estimateCost: (args: {
      provider: string;
      model: string;
      tokens: UsageTokens;
      lastRequestInputTokens?: number | null;
      smallestRequestInputTokens?: number | null;
      at: string;
    }): Promise<{ cost: number | null; basis: string | null }> => this.#call("usage.estimateCost", { ...args }),
    inputPrice: (provider: string, model: string): Promise<number | null> =>
      this.#call("usage.inputPrice", { provider, model }),
    collect: async (args: {
      agent: { id: string; model: string };
      session: { id: string; provider: string; createdAt: string };
      method: string;
      params: unknown;
      turnModel: string | null;
      collectionStartedAt: string;
      accountCoversModel: boolean;
      keyOnlyProvider: boolean;
    }): Promise<UsageAction[]> => (await this.#call<{ actions: UsageAction[] }>("usage.collect", { ...args })).actions,
  };

  readonly text = {
    finishCheckPrompt: (input: Record<string, unknown>): Promise<string> => this.#call("text.finishCheckPrompt", input),
    finishCheckGap: (result: { verdict: string; missing?: string | null }): Promise<string | null> =>
      this.#call("text.finishCheckGap", { ...result }),
    steerNote: (sender: "user" | "teammate"): Promise<string> => this.#call("text.steerNote", { sender }),
    sectionTeammatesUpdate: (current: unknown, ...delivered: [unknown?]): Promise<string | null> =>
      this.#call(
        "text.sectionTeammatesUpdate",
        delivered.length === 0 ? { current } : { current, delivered: delivered[0] },
      ),
    savedLoginsUpdate: (delivered: boolean | undefined, current: boolean): Promise<string | null> =>
      this.#call("text.savedLoginsUpdate", delivered === undefined ? { current } : { current, delivered }),
    isTurnContextBlock: (text: string): Promise<boolean> => this.#call("text.isTurnContextBlock", { text }),
    withoutTurnContext: (text: string): Promise<string> => this.#call("text.withoutTurnContext", { text }),
    teammatePrompts: (
      prompt: string,
    ): Promise<
      {
        senderAgentId: string;
        messageId: string;
        replyToMessageId: string | null;
        expectsReply: boolean;
        text: string;
      }[]
    > => this.#call("text.teammatePrompts", { prompt }),
    restartedResultInput: (
      input: readonly InputItem[],
      restarted: { routine: boolean; result: boolean },
    ): Promise<InputItem[]> => this.#call("text.restartedResultInput", { input, ...restarted }),
    combinedPromptInput: (
      inputs: readonly (readonly InputItem[])[],
      unanswered: readonly string[],
      agentNames: Readonly<Record<string, string>>,
      stillWorking: readonly string[],
    ): Promise<InputItem[]> => this.#call("text.combinedPromptInput", { inputs, unanswered, agentNames, stillWorking }),
    taskReportFraming: (taskId: string, report: unknown, waiting: readonly string[]): Promise<string[]> =>
      this.#call("text.taskReportFraming", { taskId, report, waiting }),
    skippedRoutineRunsNote: (skipped: unknown, limit: number): Promise<string> =>
      this.#call("text.skippedRoutineRunsNote", { skipped, limit }),
    messageIds: (
      threadId: string,
      turnId: string,
      callId: string,
    ): Promise<{ attachments: string; visualReply: string; backdrop: string }> =>
      this.#call("text.messageIds", { threadId, turnId, callId }),
    visualReplyFileName: (title: string): Promise<string> => this.#call("text.visualReplyFileName", { title }),
    toolGuidance: (namespace: string, tool: string, passwordVault = true): Promise<string[]> =>
      this.#call("text.toolGuidance", { namespace, tool, passwordVault }),
    deferredNote: (kind: "default" | "codex" | "opencode" | "antigravity"): Promise<string> =>
      this.#call("text.deferredNote", { kind }),
    deliveryPromptInput: (input: {
      context: Record<string, unknown>;
      sources: Record<string, unknown>;
      resolved: Record<string, unknown>;
    }): Promise<InputItem[]> => this.#call("text.deliveryPromptInput", input),
    liveVoicePrompt: (voice: { request: string; heard: readonly { role: string; text: string }[] }): Promise<string> =>
      this.#call("text.liveVoicePrompt", { ...voice }),
    developerInstructions: (input: {
      agent: Record<string, unknown>;
      sharedRoot: string;
      agentDefaults: Record<string, unknown>;
      options: Record<string, unknown>;
      env: Record<string, unknown>;
    }): Promise<string> => this.#call("text.developerInstructions", input),
    toolCatalogNames: (provider: string, browserAllowed: boolean, hidden: readonly string[]): Promise<string> =>
      this.#call("text.toolCatalogNames", { provider, browserAllowed, hidden }),
  };
}

export function createRustRuntime(
  client:
    | (RuntimeRpc & {
        readonly status: string;
        onStatus?: (listener: (status: string) => void) => unknown;
        onEvent?: RuntimeEvents["onEvent"];
      })
    | null
    | undefined,
  env: Readonly<Record<string, string | undefined>> = process.env,
  app?: DataInit & { logger?: { info(message: string): void; warn(message: string): void } },
): RustRuntime | null {
  if (!rustRuntimeEnabled(env) || !client || client.status !== "ready") return null;
  const events = client.onEvent ? { onEvent: client.onEvent.bind(client) } : undefined;
  const runtime = new RustRuntime(client, events, { parts: rustRuntimeParts(env) });
  if (runtime.uses("data") && app) {
    const { logger, userData, appVersion } = app;
    void runtime.data.init({ userData, appVersion }).then(
      (result) =>
        result.enabled
          ? logger?.info(`The Rust runtime reads its data from ${result.path ?? "the app database"}.`)
          : logger?.warn(
              `The Rust runtime keeps its data reads on the app. ${result.reason ?? "The sidecar did not open the app database."}`,
            ),
      (error: unknown) =>
        logger?.warn(
          `The Rust runtime keeps its data reads on the app. ${error instanceof Error ? error.message : String(error)}`,
        ),
    );
  }
  let lost = false;
  client.onStatus?.((status) => {
    if (status === "ready") {
      if (!lost) return;
      lost = false;
      void runtime.restarted().catch(() => undefined);
    } else if (!lost) {
      lost = true;
      runtime.connectionLost();
    }
  });
  return runtime;
}
