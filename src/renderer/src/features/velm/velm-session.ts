import type { AppTextKey } from "@codebot/i18n";
import { useText } from "@codebot/ui/text";
import { classifyUserError, type UserErrorKind } from "@codebot/user-errors";
import { createEffect, createSignal, onSettled, untrack } from "solid-js";
import {
  type VelmBoard,
  type VelmClock,
  type VelmFileToSave,
  type VelmFrameErrorCode,
  type VelmHostCommand,
  type VelmSaveOutcome,
  type VelmTheme,
  velmEmbedOrigin,
  velmFrameUrl,
} from "./velm-embed-protocol";
import { connectVelmFrame, type VelmFrameBridge, type VelmFrameError, type VelmFrameListener } from "./velm-frame";
import type { VelmGpuSupport, VelmHost, VelmHostStatus, VelmLiveConnection, VelmPort } from "./velm-port";
import {
  provideVelmFlush,
  takeVelmBoardRequest,
  takeVelmCommandRequest,
  velmBoardRequest,
  velmCommandRequest,
} from "./velm-requests";
import {
  provideVelmSettings,
  publishVelmSettings,
  publishVelmSettingsPhase,
  type VelmSettingsPhase,
} from "./velm-settings";
import { VELM_STAGE_FOLDER } from "./velm-stage";
import { readVelmTheme, watchVelmTheme } from "./velm-theme";

const HELLO_LIMIT_MS = 20_000;
const READY_LIMIT_MS = 45_000;
const RELOAD_FLUSH_MS = 3_000;
const FOLDER_PATH = `/${VELM_STAGE_FOLDER}/`;

const SAVE_REASONS: Partial<Record<UserErrorKind, AppTextKey>> = {
  "file-permission": "velm.saveDenied",
  storage: "velm.saveDiskFull",
  "read-only": "velm.saveReadOnly",
  "not-found": "velm.saveFolderMissing",
};

export type VelmFailure = Extract<VelmFrameErrorCode, "unauthorized" | "api-unreachable" | "init-timeout" | "internal">;

export type VelmCover =
  | { readonly kind: "starting" }
  | { readonly kind: "unavailable" }
  | { readonly kind: "no-webgpu" }
  | { readonly kind: "down"; readonly detail: string | null }
  | { readonly kind: "silent" }
  | { readonly kind: "failed"; readonly failure: VelmFailure; readonly detail: string | null };

interface VelmFrameSpec {
  readonly url: string;
  readonly key: number;
}

export interface VelmSessionView {
  readonly frame: VelmFrameSpec | null;
  readonly live: boolean;
  readonly cover: VelmCover | null;
  readonly reconnecting: boolean;
  readonly retrying: boolean;
  readonly reloading: boolean;
  readonly presenting: boolean;
  readonly board: VelmBoard | null;
}

export interface VelmSessionOptions {
  readonly clock?: () => VelmClock | null;
  readonly locale?: () => string | null;
  readonly openSettings?: () => void;
}

export interface VelmSession {
  readonly view: () => VelmSessionView;
  readonly attachFrame: (frame: HTMLIFrameElement) => void;
  readonly frameLoaded: () => void;
  readonly retry: () => void;
  readonly reload: () => void;
  readonly endPresentation: () => void;
  readonly runCommand: (id: VelmHostCommand) => void;
}

interface VelmFault {
  readonly failure: VelmFailure;
  readonly detail: string | null;
}

function frameDocument(frame: HTMLIFrameElement | null): Document | null {
  try {
    return frame?.contentDocument ?? null;
  } catch {
    return null;
  }
}

function insideVelm(document: Document): boolean {
  try {
    return document.location.pathname.startsWith(FOLDER_PATH);
  } catch {
    return false;
  }
}

function stopped(status: VelmHostStatus | null): boolean {
  return status?.state === "failed" || status?.state === "stopped";
}

function statusDetail(status: VelmHostStatus | null): string | null {
  return status?.state === "failed" ? status.message : null;
}

function failureOf(code: VelmFrameErrorCode): VelmFailure {
  return code === "unauthorized" || code === "api-unreachable" || code === "init-timeout" ? code : "internal";
}

export function createVelmSession(port: VelmPort, shown: () => boolean, options: VelmSessionOptions = {}): VelmSession {
  const clock = options.clock ?? (() => null);
  const locale = options.locale ?? (() => null);
  const openSettings = options.openSettings;
  const { t, errorMessage } = useText();
  const host = port.host;
  const origin = velmEmbedOrigin(window.location);

  let disposed = false;
  let stage: boolean | null = null;
  let gpu: VelmGpuSupport | null = null;
  let status: VelmHostStatus | null = null;
  let connection: VelmLiveConnection | null = null;
  let connecting = false;
  let retrying = false;
  let reloading = false;
  let connectFailed = false;
  let connectDetail: string | null = null;
  let frameSpec: VelmFrameSpec | null = null;
  let frameCount = 0;
  let frameElement: HTMLIFrameElement | null = null;
  let bridge: VelmFrameBridge | null = null;
  let frameDoc: Document | null = null;
  let initialized = false;
  let live = false;
  let limitTimer: number | undefined;
  let silent = false;
  let fault: VelmFault | null = null;
  let reconnected = false;
  let chasedGeneration: number | null = null;
  let statusAtConnect: VelmHostStatus | null = null;
  let frameBoard: string | null = null;
  let carriedBoard: string | null = null;
  let retryCover: VelmCover | null = null;
  let board: VelmBoard | null = null;
  let visible = untrack(shown);
  let sentClock: VelmClock | null = null;
  let sentLocale: string | null = null;
  let presenting = false;

  const waiting = () => connecting || retrying;
  const checked = () => stage === true && gpu !== null && gpu !== "no";

  const velmdDown = () => frameSpec !== null && status !== statusAtConnect && stopped(status);

  const cover = (): VelmCover | null => {
    if (!host || origin === null || status?.state === "disabled" || stage === false) return { kind: "unavailable" };
    if (gpu === "no") return { kind: "no-webgpu" };
    if (fault) return { kind: "failed", failure: fault.failure, detail: fault.detail };
    if (retrying && retryCover) return retryCover;
    if (!waiting() && connectFailed) return { kind: "down", detail: connectDetail ?? statusDetail(status) };
    if (!waiting() && velmdDown()) return { kind: "down", detail: statusDetail(status) };
    if (silent) return { kind: "silent" };
    return live ? null : { kind: "starting" };
  };

  const snapshot = (): VelmSessionView => {
    const current = cover();
    return {
      frame: frameSpec,
      live,
      cover: current,
      reconnecting: live && current === null && (waiting() || status?.state === "starting"),
      retrying,
      reloading,
      presenting: presenting && live && current === null,
      board,
    };
  };

  let settingsPhase: VelmSettingsPhase = "idle";
  const publishPhase = (current: VelmSessionView) => {
    const next: VelmSettingsPhase =
      current.cover === null
        ? current.live
          ? "ready"
          : "starting"
        : current.cover.kind === "starting"
          ? "starting"
          : "unavailable";
    if (next === settingsPhase) return;
    settingsPhase = next;
    publishVelmSettingsPhase(next);
  };

  const [view, setView] = createSignal<VelmSessionView>(snapshot());
  const render = () => {
    if (disposed) return;
    const current = snapshot();
    setView(current);
    if (openSettings) publishPhase(current);
  };

  const armLimit = (limitMs: number) => {
    window.clearTimeout(limitTimer);
    limitTimer = window.setTimeout(() => {
      if (disposed || live) return;
      silent = true;
      render();
    }, limitMs);
  };

  const stopFrame = () => {
    window.clearTimeout(limitTimer);
    bridge?.stop();
    bridge = null;
    frameElement = null;
    frameDoc = null;
    frameSpec = null;
    initialized = false;
    live = false;
    presenting = false;
    board = null;
  };

  const mountFrame = () => {
    if (origin === null) return;
    stopFrame();
    silent = false;
    fault = null;
    frameCount += 1;
    frameBoard = takeVelmBoardRequest() ?? carriedBoard;
    carriedBoard = null;
    frameSpec = { url: velmFrameUrl(window.location.href, frameBoard), key: frameCount };
    armLimit(HELLO_LIMIT_MS);
  };

  const dropFrame = () => {
    carriedBoard = live ? null : frameBoard;
    stopFrame();
  };

  const deliverRequest = () => {
    if (!live || !bridge) return;
    const id = takeVelmBoardRequest();
    if (id !== null) bridge.openBoard(id);
    const command = takeVelmCommandRequest();
    if (command !== null) bridge.runCommand(command);
  };

  const endPresentation = () => {
    if (!presenting) return;
    presenting = false;
    bridge?.endPresentation();
    render();
  };

  const look = (theme: VelmTheme = readVelmTheme()): VelmTheme => {
    sentClock = untrack(clock);
    sentLocale = untrack(locale);
    return { ...theme, clock: sentClock, locale: sentLocale };
  };

  const initFrame = () => {
    if (!bridge || !connection || frameDoc === null) return;
    if (!bridge.init(connection, look())) return;
    initialized = true;
    if (!live) armLimit(READY_LIMIT_MS);
  };

  const useConnection = (next: VelmLiveConnection) => {
    if (connection !== null && next.generation !== connection.generation) reconnected = false;
    connection = next;
    statusAtConnect = status;
    connectFailed = false;
    connectDetail = null;
    if (frameSpec !== null) initFrame();
    else if (checked()) mountFrame();
  };

  const newerRunning = (current: VelmLiveConnection) => {
    const latest = status;
    if (latest?.state !== "running" || latest.generation === null || current.generation === null) return false;
    if (latest.generation <= current.generation || latest.generation === chasedGeneration) return false;
    chasedGeneration = latest.generation;
    return true;
  };

  const connect = () => {
    if (!host || connecting || disposed || status?.state === "disabled") return;
    connecting = true;
    render();
    host.connect().then(
      (next) => {
        connecting = false;
        if (disposed) return;
        useConnection(next);
        if (newerRunning(next)) connect();
        render();
      },
      (error: unknown) => {
        connecting = false;
        if (disposed) return;
        const fallback = t("velm.down.description");
        const detail = errorMessage(error, fallback);
        connectFailed = true;
        connectDetail = detail === fallback ? null : detail;
        render();
      },
    );
  };

  const check = () => {
    if (!host || origin === null) return;
    const stageRead = stage === true ? Promise.resolve(true) : port.readStage();
    void Promise.all([stageRead, port.probeGpu()]).then(([present, support]) => {
      if (disposed) return;
      stage = present;
      gpu = support;
      if (checked()) connect();
      render();
    });
  };

  const onStatus = (next: VelmHostStatus) => {
    if (disposed) return;
    status = next;
    if (next.state === "running" && checked() && !waiting()) {
      const current = connection;
      const restarted =
        current !== null &&
        next.generation !== null &&
        current.generation !== null &&
        next.generation !== current.generation;
      if (connectFailed || restarted) connect();
    }
    render();
  };

  const recover = (error: VelmFrameError) => {
    if (waiting() || (status !== null && status.state !== "running")) return;
    if (reconnected) {
      window.clearTimeout(limitTimer);
      fault = { failure: failureOf(error.code), detail: error.message };
      return;
    }
    reconnected = true;
    connect();
  };

  let saving: Promise<unknown> = Promise.resolve();

  const saveFailure = (error: unknown): string => {
    const reason = SAVE_REASONS[classifyUserError(error)];
    return reason ? t(reason) : errorMessage(error, t("velm.saveFailed"));
  };

  const saveOnHost =
    (save: NonNullable<VelmHost["saveFile"]>) =>
    (file: VelmFileToSave | null): Promise<VelmSaveOutcome> => {
      if (file === null) return Promise.resolve({ saved: false, error: t("velm.saveUnreadable") });
      const next = saving.then(() =>
        save({ name: file.name, mime: file.mime, bytes: new Uint8Array(file.bytes) }).then(
          (saved): VelmSaveOutcome => (saved ? { saved: true } : { saved: false }),
          (error: unknown): VelmSaveOutcome => ({ saved: false, error: saveFailure(error) }),
        ),
      );
      saving = next;
      return next;
    };

  const listener: VelmFrameListener = {
    ...(host?.saveFile ? { saveFile: saveOnHost(host.saveFile) } : {}),
    hello: (supported) => {
      if (!supported) {
        stage = false;
        stopFrame();
        render();
        return;
      }
      const document = frameDocument(frameElement);
      if (document !== frameDoc) {
        frameDoc = document;
        initialized = false;
        live = false;
      }
      silent = false;
      initFrame();
      render();
    },
    ready: () => {
      window.clearTimeout(limitTimer);
      live = true;
      frameBoard = null;
      silent = false;
      reconnected = false;
      fault = null;
      if (!visible) bridge?.setVisible(false);
      deliverRequest();
      render();
    },
    state: (next) => {
      board = next;
      render();
    },
    error: (error) => {
      if (!error.fatal) return;
      switch (error.code) {
        case "no-webgpu":
        case "gpu-unavailable":
          gpu = "no";
          stopFrame();
          break;
        case "unauthorized":
        case "api-unreachable":
          recover(error);
          break;
        default:
          window.clearTimeout(limitTimer);
          fault = { failure: failureOf(error.code), detail: error.message };
      }
      render();
    },
    openLink: (url) => {
      void port.openUrl(url).catch(() => undefined);
    },
    presentation: (active) => {
      if (active && !visible) {
        bridge?.endPresentation();
        return;
      }
      presenting = active;
      render();
    },
    ...(openSettings ? { settings: publishVelmSettings, openSettings } : {}),
  };

  const runCommand = (id: VelmHostCommand) => {
    if (live && bridge) bridge.runCommand(id);
  };

  const attachFrame = (element: HTMLIFrameElement) => {
    bridge?.stop();
    frameElement = element;
    frameDoc = null;
    initialized = false;
    bridge = origin === null ? null : connectVelmFrame(() => element.contentWindow, origin, listener);
  };

  const frameLoaded = () => {
    if (disposed || !frameElement) return;
    const document = frameDocument(frameElement);
    if (document?.location.href === "about:blank") return;
    if (document === null || !insideVelm(document)) {
      stopFrame();
      fault = { failure: "internal", detail: null };
      render();
      return;
    }
    if (document === frameDoc) return;
    frameDoc = null;
    initialized = false;
    live = false;
    armLimit(HELLO_LIMIT_MS);
    render();
  };

  const retry = () => {
    if (!host || retrying || disposed) return;
    const current = cover();
    if (current?.kind === "no-webgpu") {
      gpu = null;
      check();
      render();
      return;
    }
    if (current?.kind !== "down") return;
    retrying = true;
    retryCover = current;
    connectFailed = false;
    render();
    host
      .restart()
      .then(
        (next) => {
          status = next;
        },
        () => undefined,
      )
      .finally(() => {
        retrying = false;
        retryCover = null;
        if (disposed) return;
        connect();
        render();
      });
  };

  const restartFrame = () => {
    reloading = false;
    if (disposed) return;
    fault = null;
    silent = false;
    reconnected = false;
    dropFrame();
    connect();
    render();
  };

  const reload = () => {
    if (!host || disposed || reloading) return;
    const current = bridge;
    if (!current || !live) {
      restartFrame();
      return;
    }
    reloading = true;
    render();
    void current.flush(RELOAD_FLUSH_MS).then(restartFrame);
  };

  createEffect(velmBoardRequest, (request) => {
    if (request !== null) deliverRequest();
  });

  createEffect(velmCommandRequest, (request) => {
    if (request !== null) deliverRequest();
  });

  createEffect(clock, (next) => {
    if (next !== sentClock && initialized) bridge?.setTheme(look());
  });

  createEffect(locale, (next) => {
    if (next !== sentLocale && initialized) bridge?.setTheme(look());
  });

  createEffect(shown, (next) => {
    if (next === visible) return;
    visible = next;
    if (!next) endPresentation();
    if (live) bridge?.setVisible(next);
  });

  const endOnEscape = (event: KeyboardEvent) => {
    if (event.key !== "Escape" || !presenting || event.defaultPrevented) return;
    event.preventDefault();
    endPresentation();
  };

  onSettled(() => {
    const stops: (() => void)[] = [];
    if (host) {
      stops.push(host.onStatus(onStatus));
      void host.status().then(onStatus, () => undefined);
    }
    stops.push(
      watchVelmTheme((theme) => {
        if (initialized) bridge?.setTheme(look(theme));
      }),
    );
    stops.push(provideVelmFlush(() => (live && bridge ? bridge.flush() : Promise.resolve(false))));
    if (openSettings) {
      stops.push(
        provideVelmSettings({
          set: (key, value) => (live && bridge ? bridge.setSetting(key, value) : false),
          refresh: () => (live && bridge ? bridge.getSettings() : false),
        }),
      );
      publishPhase(snapshot());
    }
    window.addEventListener("keydown", endOnEscape);
    stops.push(() => window.removeEventListener("keydown", endOnEscape));
    check();
    return () => {
      disposed = true;
      window.clearTimeout(limitTimer);
      for (const stop of stops) stop();
      bridge?.stop();
      bridge = null;
    };
  });

  return { view, attachFrame, frameLoaded, retry, reload, endPresentation, runCommand };
}
