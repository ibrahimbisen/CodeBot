// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: replies are JSON from the Rust helper; the typed wrappers name the shape the fixtures pin.
// biome-ignore-all lint/plugin: the request method is generic JSON in and out, like RustBridgeClient.request.
import {
  AGENT_PROVIDER_DESCRIPTORS,
  type AgentProviderId,
  agentProviderCliName,
  agentProviderDescriptor,
} from "@codebot/contracts/agent-providers";
import type {
  BitwardenConnectorStatus,
  BitwardenHostConnectInput,
  InstalledSkill,
  MarketplaceSkillDetail,
} from "@codebot/contracts/ipc";
import { Effect } from "effect";
import type { LocalSkillListing } from "../../backend/agent/skill-tools";
import type { Measurement, MeasureOptions, MeasureTarget } from "../local-model-servers/server-measure";
import { RustBridgeBusyError, type RustBridgeClient, RustBridgeRpcError, RustBridgeUnavailableError } from "./client";

/** Off by default. Set CODEBOT_RUST_SERVICES=1 to run the skill install state, skill lock writes, local skill library and local model server reads in Rust (crate codebot-services). */
export function rustServicesEnabled(env: NodeJS.ProcessEnv = process.env): boolean {
  const value = env.CODEBOT_RUST_SERVICES?.trim().toLowerCase();
  return value === "1" || value === "true" || value === "on";
}

/**
 * The `services:*` methods run in the shared Rust core connection (`codebot-core` registers every name of
 * `codebot_services::dispatch::METHODS`). Pass `getRustBridge()` or any object with the same `request`.
 * A failed call rejects with `RustBridgeRpcError` (`code` is the JSON-RPC code, `message` the Rust text).
 */
export type ServicesRpc = Pick<RustBridgeClient, "request">;

/** Gives the services connection to use now, or undefined for the TypeScript code. */
export type ServicesSource = () => Promise<ServicesRpc | undefined>;

const METHOD_NOT_FOUND = -32601;
/** `codebot_services::NOT_RUN`: the call did not run and nothing changed (the Rust secret cipher has no key). */
const NOT_RUN = -32010;

/**
 * A Rust call that did not run: the sidecar is not ready or has too many open requests, or it does not know the
 * method. Nothing changed on disk, so the caller runs its TypeScript code instead.
 */
export class RustServicesNotRun extends Error {
  override name = "RustServicesNotRun";
  /** True when the sidecar was not ready or was busy: a later call can run. */
  readonly transient: boolean;
  constructor(message: string, transient = false) {
    super(message);
    this.transient = transient;
  }
}

/**
 * The error a services call rejects with: `RustServicesNotRun` when the call did not run, a plain `Error` with the
 * Rust text for a failure of the service (the same English text the TypeScript code throws), else the bridge error
 * (time-out, crash).
 */
function servicesFailure(error: unknown): unknown {
  if (error instanceof RustBridgeUnavailableError || error instanceof RustBridgeBusyError)
    return new RustServicesNotRun(error.message, true);
  if (error instanceof RustBridgeRpcError)
    return error.code === METHOD_NOT_FOUND || error.code === NOT_RUN
      ? new RustServicesNotRun(error.message)
      : new Error(error.message);
  return error;
}

/**
 * Runs `rust` when `source` gives a services connection, else `typescript`. A failure whose cause is
 * `RustServicesNotRun` also runs `typescript`. `rust` must make its Rust calls before it changes anything itself.
 */
export function viaRustServices<A, E extends { readonly cause: unknown }>(
  source: ServicesSource,
  rust: (api: SkillServicesApi) => Effect.Effect<A, E>,
  typescript: () => Effect.Effect<A, E>,
): Effect.Effect<A, E> {
  return Effect.flatMap(
    Effect.promise(() => source().catch(() => undefined)),
    (client): Effect.Effect<A, E> =>
      client
        ? rust(skillServicesApi(client)).pipe(
            Effect.catchIf(
              (failure) => failure.cause instanceof RustServicesNotRun,
              () => typescript(),
            ),
          )
        : typescript(),
  );
}

/**
 * `viaRustServices` for code that goes on in TypeScript: `{ value }` with the Rust result, or undefined when the
 * caller must run its TypeScript code.
 */
export function tryRustServices<A, E extends { readonly cause: unknown }>(
  source: ServicesSource,
  rust: (api: SkillServicesApi) => Effect.Effect<A, E>,
): Effect.Effect<{ readonly value: A } | undefined, E> {
  return viaRustServices(
    source,
    (api) => Effect.map(rust(api), (value) => ({ value })),
    () => Effect.succeed(undefined),
  );
}

/**
 * The shared core connection when CODEBOT_RUST_SERVICES is on and the core sidecar (CODEBOT_RUST_CORE) runs;
 * otherwise undefined, and the caller runs its TypeScript code. The bridge module loads only when the flag is on.
 */
export async function rustServicesClient(env: NodeJS.ProcessEnv = process.env): Promise<ServicesRpc | undefined> {
  if (!rustServicesEnabled(env)) return undefined;
  const { getRustBridge } = await import("./index");
  return getRustBridge();
}

type ServicesScenario = { results: unknown[]; tree: Record<string, string> };

/** Typed wrappers for the methods the app is most likely to switch first (all pure, no files). */
export function servicesApi(client: ServicesRpc) {
  return {
    hostScanTargets: (input: string) =>
      client.request("services:models.hostScan", { input }) as Promise<string[] | null>,
    parseGpuStatus: (body: string) =>
      client.request("services:models.gpu", { body }) as Promise<{
        format: "json" | "nvidia-smi" | "dcgm";
        gpus: {
          index: number;
          name: string | null;
          utilizationPercent: number | null;
          memoryUsedBytes: number | null;
          memoryTotalBytes: number | null;
        }[];
      } | null>,
    bitwardenServerAddress: (value: string) =>
      client.request("services:bw.serverAddress", { value }) as Promise<string | null>,
    githubAppConfig: (env: Record<string, string>) =>
      client.request("services:connectors.githubConfig", { env }) as Promise<{ clientId: string; slug: string } | null>,
    /** Scratch-folder scenario: lock file install tracking and writes (`list`, `install`, `setEnabled`, ...). */
    skillInstallState: (params: { files: Record<string, unknown>; ops: unknown[]; [key: string]: unknown }) =>
      client.request("services:skills.installState", params) as Promise<ServicesScenario>,
    /** Scratch-folder scenario: local skill library, including create and revise from a workspace folder. */
    localSkillLibrary: (params: { files: Record<string, unknown>; ops: unknown[]; [key: string]: unknown }) =>
      client.request("services:skills.localLibrary", params) as Promise<ServicesScenario>,
    agentCommandForm: (command: string, platform: string = process.platform) =>
      client.request("services:agents.commandForm", { command, platform }) as Promise<"path" | "home" | "name" | null>,
  };
}

/** The skill folder facts of an agent's provider (`agentProviderDescriptor(provider).skillFolders` and friends). */
export interface SkillFolderProvider {
  reads: readonly string[];
  cliName: string;
  allFolders: readonly string[];
}

/** The folder facts `listFolderSkills` uses for this provider. */
export function skillFolderProvider(provider: AgentProviderId): SkillFolderProvider {
  return {
    reads: [...agentProviderDescriptor(provider).skillFolders],
    cliName: agentProviderCliName(provider),
    allFolders: [...new Set(AGENT_PROVIDER_DESCRIPTORS.flatMap((descriptor) => descriptor.skillFolders))],
  };
}

/** The skill detail fields an install writes into the lock. */
type SkillInstallDetail = Pick<
  MarketplaceSkillDetail,
  "id" | "versionId" | "slug" | "name" | "version" | "bundleSha256" | "description"
>;

/** Writes can take a while on a slow disk (a bundle is up to 10 MB); reads use the client's default. */
const SKILL_WRITE_TIMEOUT_MS = 120_000;

const toBase64 = (bytes: Uint8Array) =>
  Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("base64");
const fromBase64 = (text: string) => new Uint8Array(Buffer.from(text, "base64"));
/** JSON has no NaN or 1.5 revisions: anything that is not a safe integer goes as 0, which Rust refuses in the TS order. */
const revisionParam = (revision: number) => (Number.isSafeInteger(revision) ? revision : 0);
/** An expected revision that is not a safe integer never matches: it goes as null, which Rust never matches either. */
const expectedParam = (expected: number) => (Number.isSafeInteger(expected) ? expected : null);

export type SkillServicesApi = ReturnType<typeof skillServicesApi>;

/**
 * The real-path skill methods (crate codebot-services, `skill_install`, `skill_lock`, `skill_state`): they read and
 * write the absolute workspace and library folders given here. Network work (catalog, receipts) stays with the caller.
 * Calls reject with the error of `servicesFailure`.
 */
function skillServicesApi(client: ServicesRpc) {
  const call = <T>(method: string, params: Record<string, unknown>, timeoutMs?: number): Promise<T> =>
    Promise.resolve()
      .then(() => client.request<T>(method, params, timeoutMs === undefined ? {} : { timeoutMs }))
      .catch((error: unknown) => {
        throw servicesFailure(error);
      });
  const read = <T>(method: string, params: Record<string, unknown>) => call<T>(method, params);
  const write = <T>(method: string, params: Record<string, unknown>) => call<T>(method, params, SKILL_WRITE_TIMEOUT_MS);
  const folders = (provider: SkillFolderProvider) => ({
    reads: [...provider.reads],
    cliName: provider.cliName,
    allFolders: [...provider.allFolders],
  });
  return {
    /** `listInstalled`: `available` is the newest version per lock `skillId` (missing: unknown). */
    listInstalled: (workspace: string, provider: SkillFolderProvider, available: Record<string, number>) =>
      read<InstalledSkill[]>("services:skills.listInstalled", { workspace, ...folders(provider), available }),
    listForChatTags: (workspace: string, provider: SkillFolderProvider, home: string, problems: boolean) =>
      read<InstalledSkill[]>("services:skills.listForChatTags", { workspace, ...folders(provider), home, problems }),
    /** `lockedSkillIds`: the lock keys in file order. */
    lockedIds: (workspace: string) => read<string[]>("services:skills.lockedIds", { workspace }),
    /** The `skillId` of each lock entry that has a catalog or local version to look up (no GitHub skills). */
    versionIds: (workspace: string) => read<string[]>("services:skills.versionIds", { workspace }),
    installedRevision: (workspace: string, skillId: string) =>
      read<number | null>("services:skills.installedRevision", { workspace, skillId }),
    packFolders: (workspace: string) => read<Record<string, string[]>>("services:skills.packFolders", { workspace }),
    /** `installResolved` without the receipt request and the runtime refresh. */
    install: (input: {
      workspace: string;
      detail: SkillInstallDetail;
      bundle: Uint8Array;
      replaceModified: boolean;
      libraryRoot?: string;
      limit: number;
    }) =>
      write<{ skill: InstalledSkill; receiptId: string }>("services:skills.install", {
        ...input,
        detail: {
          id: input.detail.id,
          versionId: input.detail.versionId,
          slug: input.detail.slug,
          name: input.detail.name,
          version: input.detail.version,
          bundleSha256: input.detail.bundleSha256,
          description: input.detail.description,
        },
        bundle: toBase64(input.bundle),
      }),
    /** True when the skill was in the lock and is removed now; false when there was nothing to remove. */
    uninstall: (workspace: string, skillId: string, removeModified: boolean) =>
      write<boolean>("services:skills.uninstall", { workspace, skillId, removeModified }),
    /** `changed` is false when the skill already had the asked state (nothing was written). */
    setEnabled: (workspace: string, skillId: string, enabled: boolean) =>
      write<{ skill: InstalledSkill; changed: boolean }>("services:skills.setEnabled", { workspace, skillId, enabled }),
    library: {
      list: (root: string) => read<LocalSkillListing>("services:skills.library.list", { root }),
      get: (root: string, id: string, revision?: number) =>
        read<MarketplaceSkillDetail>("services:skills.library.get", {
          root,
          id,
          revision: revision === undefined ? null : revisionParam(revision),
        }),
      revisions: (root: string, id: string) => read<number[]>("services:skills.library.revisions", { root, id }),
      bundle: async (root: string, id: string, revision: number) =>
        fromBase64(
          await read<string>("services:skills.library.bundle", { root, id, revision: revisionParam(revision) }),
        ),
      createFromBundle: (root: string, bundle: Uint8Array) =>
        write<MarketplaceSkillDetail>("services:skills.library.createFromBundle", { root, bundle: toBase64(bundle) }),
      reviseFromBundle: (root: string, id: string, expected: number, bundle: Uint8Array) =>
        write<MarketplaceSkillDetail>("services:skills.library.reviseFromBundle", {
          root,
          id,
          expected: expectedParam(expected),
          bundle: toBase64(bundle),
        }),
      /** `workspace` is null when the agent is unknown (the call then fails with "Choose a local agent first."). */
      createFromSource: (root: string, workspace: string | null, source: string) =>
        write<MarketplaceSkillDetail>("services:skills.library.createFromSource", { root, workspace, source }),
      reviseFromSource: (root: string, workspace: string | null, id: string, expected: number, source: string) =>
        write<MarketplaceSkillDetail>("services:skills.library.reviseFromSource", {
          root,
          workspace,
          id,
          expected: expectedParam(expected),
          source,
        }),
      withdraw: (root: string, id: string, revision: number) =>
        write<null>("services:skills.library.withdraw", { root, id, revision: revisionParam(revision) }),
    },
  };
}

/**
 * A local model server reading in Rust (`services:models.measureServer`: the HTTP reads of crate codebot-services, with
 * the same limits, texts and parallel reads as `measureServer`). Resolves to the reading, or to undefined when the
 * TypeScript reader must run: the flag is off, Rust did not run the call, or the call failed (`onFailure` gets the
 * error; a reading has no failure of its own, its problems are texts in the reading).
 */
export async function measureServerInRust(
  source: ServicesSource,
  target: MeasureTarget,
  options: MeasureOptions,
  onFailure: (error: unknown) => void,
): Promise<Measurement | undefined> {
  const client = await source().catch(() => undefined);
  if (!client) return undefined;
  try {
    // The models list, then the kind probes, then one more read, each up to timeoutMs; the GPU read runs beside them.
    return await client.request<Measurement>(
      "services:models.measureServer",
      { target, options },
      { timeoutMs: 3 * options.timeoutMs + 5_000 },
    );
  } catch (error) {
    const failure = servicesFailure(error);
    if (!(failure instanceof RustServicesNotRun)) onFailure(failure);
    return undefined;
  }
}

/** Why Rust made the `secret-storage.key` file during a call (the TypeScript warning's `reason`). */
export type KeyFileReason = "unavailable" | "decrypt";

/**
 * What the Rust secret cipher needs for one call (`codebot_services::secret_cipher::StorageParams`): the app facts
 * of `createSecretStorage`, and what Electron's `safeStorage.isEncryptionAvailable()` says now. Rust then never makes
 * a Keychain item, `Local State` key or keyring password itself.
 */
interface SecretStorageParams {
  platform: NodeJS.Platform;
  appName: string;
  userData: string;
  keyPath: string;
  ready: boolean;
  available: boolean;
  linuxBackend: string | null;
  unavailableMessage: string;
}

/** The link from a TypeScript secret cipher (`SecretStorageCipher.rust`) to the same cipher in Rust. */
export interface RustSecretStorage {
  /** The same object for every cipher of one secret storage: Rust is asked for its key once. */
  readonly link: object;
  params: () => SecretStorageParams;
  /** Rust made the key file: the warning and `madeKeyFile()` of the TypeScript cipher. */
  keyFileMade: (reason: KeyFileReason) => void;
}

/** A cipher that may have a Rust twin (stores take any cipher; test ciphers have none). */
export interface MaybeRustCipher {
  readonly rust?: RustSecretStorage | undefined;
}

/** A custom agent entry as `custom-agents.json` keeps it (`CustomAgentStore`). */
interface StoredCustomAgent {
  id: string;
  name: string;
  command: string;
  args: string[];
  envNames: string[];
  usagePrompt: string | null;
  secret?: string | null | undefined;
}

/** What `CustomAgentStore` keeps in memory: the file entries with their secret values (null when unreadable). */
interface CustomAgentState {
  readOnly: boolean;
  entries: readonly { stored: StoredCustomAgent; values: Readonly<Record<string, string>> | null }[];
}

/** The state after a Rust call. */
export interface CustomAgentSnapshot extends CustomAgentState {
  /** `load` only: there is no file, so the store stays as it is. */
  missing: boolean;
}

export type ConnectorKind = "github" | "onepassword" | "bitwarden";

/** The first Keychain or keyring read can wait for a person (macOS prompt): give it time. */
const SECRET_PREPARE_TIMEOUT_MS = 600_000;
const SECRET_TIMEOUT_MS = 120_000;

type KeyFileResult = { keyFileMade?: KeyFileReason | null };
/** A cipher call: its value, or the error the TypeScript cipher throws (a value, so that it can carry `keyFileMade`). */
type CipherResult<T> = KeyFileResult & ({ value: T } | { error: string });

function cipherValue<T>(result: CipherResult<T>): T {
  if ("error" in result) throw new Error(result.error);
  return result.value;
}

/**
 * The secret store methods (`codebot_services::dispatch::SECRET_STORE_METHODS`): the app's secret cipher, the custom
 * agents file and the connector files, read and written by Rust with the same bytes as the TypeScript stores. Calls
 * reject with the error of `servicesFailure` (`RustServicesNotRun` when Rust has no key: nothing changed).
 */
function secretStoresApi(client: ServicesRpc, storage: RustSecretStorage) {
  const call = async <T>(method: string, params: Record<string, unknown>, timeoutMs = SECRET_TIMEOUT_MS) => {
    let result: T;
    try {
      result = await client.request<T>(method, { ...params, storage: storage.params() }, { timeoutMs });
    } catch (error) {
      throw servicesFailure(error);
    }
    const made = (result as KeyFileResult | null)?.keyFileMade;
    if (made) storage.keyFileMade(made);
    return result;
  };
  return {
    /** Gets Electron's key in Rust now (the Keychain prompt shows here); false: Rust cannot, stay on TypeScript. */
    prepare: async () =>
      (
        await call<{ value: boolean; reason: string | null }>(
          "services:secretStorage.prepare",
          {},
          SECRET_PREPARE_TIMEOUT_MS,
        )
      ).value,
    canPersist: async () => cipherValue(await call<CipherResult<boolean>>("services:secretStorage.canPersist", {})),
    /** Rejects with the TypeScript cipher's error text when nothing can keep the value. */
    encrypt: async (value: string) =>
      Buffer.from(cipherValue(await call<CipherResult<string>>("services:secretStorage.encrypt", { value })), "base64"),
    decrypt: async (value: Buffer) =>
      cipherValue(
        await call<CipherResult<string>>("services:secretStorage.decrypt", { value: value.toString("base64") }),
      ),
    /** `state` is what the store holds now (a change works on it, not on the file, like the TypeScript store). */
    agents: {
      load: (path: string) => call<CustomAgentSnapshot>("services:agents.load", { path }),
      save: (path: string, state: CustomAgentState, input: unknown) =>
        call<CustomAgentSnapshot>("services:agents.save", { path, state, input }),
      remove: (path: string, state: CustomAgentState, id: string) =>
        call<CustomAgentSnapshot>("services:agents.remove", { path, state, id }),
    },
    connectors: {
      load: <R>(kind: ConnectorKind, path: string) =>
        call<{ record: R | null; error: string | null }>("services:connectors.load", { kind, path }),
      write: (kind: ConnectorKind, path: string, record: unknown) =>
        call<KeyFileResult>("services:connectors.write", { kind, path, record }).then(() => undefined),
      clear: (kind: ConnectorKind, path: string) =>
        client.request("services:connectors.clear", { kind, path }, { timeoutMs: SECRET_TIMEOUT_MS }).then(
          () => undefined,
          (error: unknown) => Promise.reject(servicesFailure(error)),
        ),
    },
  };
}

export type SecretStoresApi = ReturnType<typeof secretStoresApi>;

const prepared = new WeakMap<object, Promise<boolean>>();

const LONE_SURROGATE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/;
const LONE_SURROGATES = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;

/**
 * `value.toWellFormed()`: each lone surrogate becomes U+FFFD. Node and Electron do the same when they give a string to
 * a child process or to `safeStorage`, so the bytes stay the same; Rust strings cannot hold a lone surrogate.
 */
export function wellFormedText(value: string): string {
  return value.replace(LONE_SURROGATES, "\uFFFD");
}

/** True when every string in `value` (deeply) is well formed: Rust strings cannot hold a lone surrogate. */
export function wellFormed(value: unknown): boolean {
  if (typeof value === "string") return !LONE_SURROGATE.test(value);
  if (Array.isArray(value)) return value.every(wellFormed);
  if (value !== null && typeof value === "object") return Object.values(value).every(wellFormed);
  return true;
}

/**
 * The secret stores API for `cipher` when `source` gives a services connection, the cipher has a Rust twin and Rust
 * got Electron's key (asked once per cipher: a denied Keychain prompt keeps the app on TypeScript); else undefined.
 */
export async function secretStoresFor(
  source: ServicesSource | undefined,
  cipher: MaybeRustCipher,
): Promise<SecretStoresApi | undefined> {
  const storage = cipher.rust;
  if (!source || !storage) return undefined;
  const client = await source().catch(() => undefined);
  if (!client) return undefined;
  const api = secretStoresApi(client, storage);
  let ready = prepared.get(storage.link);
  if (!ready) {
    ready = api.prepare().catch((error: unknown) => {
      // The sidecar was not ready or was busy: ask again at the next call. Other answers are kept.
      if (error instanceof RustServicesNotRun && error.transient) prepared.delete(storage.link);
      return false;
    });
    prepared.set(storage.link, ready);
  }
  return (await ready) ? api : undefined;
}

/**
 * Runs `rust` with the secret stores API, or `typescript` when Rust is off, has no key, or did not run the call
 * (`RustServicesNotRun`). Any other Rust failure fails with `failure(error)` (an `Error` with the Rust text).
 */
export function viaRustSecretStores<A, E>(
  source: ServicesSource | undefined,
  cipher: MaybeRustCipher,
  rust: (api: SecretStoresApi) => Promise<A>,
  typescript: () => Effect.Effect<A, E>,
  failure: (error: unknown) => E,
): Effect.Effect<A, E> {
  return Effect.flatMap(
    Effect.promise(() =>
      secretStoresFor(source, cipher).then((api) =>
        api
          ? rust(api).then(
              (value): { value: A } | { error: unknown } => ({ value }),
              (error: unknown) => ({ error }),
            )
          : undefined,
      ),
    ),
    (outcome): Effect.Effect<A, E> => {
      if (!outcome || ("error" in outcome && outcome.error instanceof RustServicesNotRun)) return typescript();
      return "value" in outcome ? Effect.succeed(outcome.value) : Effect.fail(failure(outcome.error));
    },
  );
}

/**
 * Runs a connector store's file work in Rust when it can run there. True: done in Rust; false: run the TypeScript
 * code (Rust is off, has no key, or did not run the call). A Rust failure fails with `failure(error)`.
 */
export function ranInRust<E>(
  source: ServicesSource | undefined,
  cipher: MaybeRustCipher,
  work: (api: SecretStoresApi) => Promise<void>,
  failure: (error: unknown) => E,
): Effect.Effect<boolean, E> {
  return viaRustSecretStores(
    source,
    cipher,
    async (api) => {
      await work(api);
      return true;
    },
    () => Effect.succeed(false),
    failure,
  );
}

/** A record for Rust: undefined values are left out by JSON anyway; a lone surrogate keeps the call in TypeScript. */
export function writeConnectorRecord(
  api: SecretStoresApi,
  kind: ConnectorKind,
  path: string,
  record: unknown,
): Promise<void> {
  if (!wellFormed(record)) return Promise.reject(new RustServicesNotRun("The text is not well formed."));
  return api.connectors.write(kind, path, record);
}

/**
 * `load()` of a connector store in Rust: the record and the error `load()` returns (a Rust failure is that error,
 * like a read failure of the TypeScript code), or undefined when the TypeScript code must run.
 */
export function loadConnectorInRust<R>(
  source: ServicesSource | undefined,
  cipher: MaybeRustCipher,
  kind: ConnectorKind,
  path: string,
): Effect.Effect<{ record: R | null; error: Error | null } | undefined> {
  type Loaded = { record: R | null; error: Error | null };
  return viaRustSecretStores<Loaded | undefined, Loaded>(
    source,
    cipher,
    async (api) => {
      const { record, error } = await api.connectors.load<R>(kind, path);
      return { record, error: error === null ? null : new Error(error) };
    },
    () => Effect.succeed(undefined),
    (error) => ({ record: null, error: error instanceof Error ? error : new Error(String(error)) }),
  ).pipe(Effect.catch((loaded) => Effect.succeed(loaded)));
}

/**
 * A services connection that also gives the events of the Rust side (the core connection and the test probe do), and
 * maybe its state (the core connection: a restart starts the Rust services again with nothing in memory).
 */
export type ServicesEventRpc = ServicesRpc &
  Pick<RustBridgeClient, "onEvent"> &
  Partial<Pick<RustBridgeClient, "onStatus">>;

export function hasServiceEvents(client: ServicesRpc): client is ServicesEventRpc {
  return typeof (client as Partial<ServicesEventRpc>).onEvent === "function";
}

/** The files of the Bitwarden host in Rust (`codebot_services::bw_host`). */
export interface BitwardenHostParams {
  storePath: string;
  dataDirectory: string;
  /** The folder and runtime target of `managedBitwardenCli`, or null when there is no managed CLI. */
  cliInstall: { directory: string; target: string } | null;
}

/**
 * A result of the host: the value, and the status with the number of the last status event before it. `instance`
 * names the host: a host made after a restart of the Rust process counts from 0 again.
 */
export interface BitwardenHostReply<T> {
  instance: string;
  seq: number;
  status: BitwardenConnectorStatus;
  value: T;
  keyFileMade: KeyFileReason | null;
}

/** The events of one host (`services:bw.changed`, `services:bw.log`, `services:bw.keyFileMade`). */
export type BitwardenHostEvent =
  | { kind: "changed"; instance: string; seq: number; status: BitwardenConnectorStatus }
  | {
      kind: "log";
      scope: string;
      level: "info" | "warn";
      message: string;
      cause: string | null;
      fields: Record<string, unknown> | null;
    }
  | { kind: "keyFileMade"; reason: KeyFileReason };

/** One CLI run takes up to 30 seconds; an unlock is several runs, and maybe a download of the CLI (5 minutes). */
const BITWARDEN_HOST_TIMEOUT_MS = 15 * 60_000;
const BITWARDEN_EVENT = "services:bw.";

/**
 * The Bitwarden connector in Rust (`services:bw.host.*`): the session, the CLI runs, the idle timer and the record file
 * stay in the Rust process. Calls reject with the error of `servicesFailure`.
 */
export function bitwardenHostApi(client: ServicesEventRpc, storage: RustSecretStorage, host: BitwardenHostParams) {
  const call = async <T>(method: string, params: Record<string, unknown> = {}) => {
    let reply: BitwardenHostReply<T>;
    try {
      reply = await client.request<BitwardenHostReply<T>>(
        `services:bw.host.${method}`,
        { ...params, host, storage: storage.params() },
        { timeoutMs: BITWARDEN_HOST_TIMEOUT_MS },
      );
    } catch (error) {
      throw servicesFailure(error);
    }
    if (reply.keyFileMade) storage.keyFileMade(reply.keyFileMade);
    return reply;
  };
  return {
    load: () => call<null>("load"),
    /** The status; a new Rust process makes the host first and reads the record file. */
    status: () => call<null>("status"),
    connect: (key: string) => call<null>("connect", { key }),
    connectWithApiKey: (input: BitwardenHostConnectInput) => call<null>("connectWithApiKey", { input }),
    disconnect: () => call<null>("disconnect"),
    dispose: () => call<null>("dispose"),
    loginsFor: <L>(origin: string) => call<L[] | null>("loginsFor", { origin }),
    secretFor: (id: string, origin: string, kind: "password" | "totp") =>
      call<string | null>("secretFor", { id, origin, kind }),
    /** The events of this host; gives the function that stops them. */
    onEvent: (listener: (event: BitwardenHostEvent) => void): (() => void) => {
      const stop = client.onEvent((name, payload) => {
        if (!name.startsWith(BITWARDEN_EVENT) || typeof payload !== "object" || payload === null) return;
        const data = payload as Record<string, unknown>;
        if (data.storePath !== host.storePath) return;
        const kind = name.slice(BITWARDEN_EVENT.length);
        if (kind === "changed" || kind === "log" || kind === "keyFileMade")
          listener({ ...data, kind } as BitwardenHostEvent);
      });
      return () => {
        stop();
      };
    },
  };
}

export type BitwardenHostApi = ReturnType<typeof bitwardenHostApi>;
