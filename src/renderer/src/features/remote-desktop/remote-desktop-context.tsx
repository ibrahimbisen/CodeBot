import type { RemoteDesktopConnectResult, RemoteDesktopErrorCode, RemoteDesktopSession } from "@codebot/contracts/ipc";
import { classifyFailure } from "@codebot/telemetry";
import {
  type RemoteStreamSettings,
  sameRemoteStream,
} from "@codebot/ui/features/remote-desktop/remote-stream-settings";
import { currentText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, flush, onSettled, untrack } from "solid-js";
import { actionToast } from "../../action-toast";
import { desktopAnalytics } from "../../analytics";
import { usePlatform } from "../../platform";
import { createSimpleContext } from "../../simple-context";
import { serverSupportsCapability } from "../servers/server-capabilities";
import { useServers } from "../servers/servers-context";
import { remoteDesktopPort } from "./remote-desktop-port";
import {
  type RemoteDesktopReconnect,
  reconnectDelay,
  reconnectLimit,
  reconnectReason,
  reconnectStep,
  serverAway,
} from "./remote-desktop-reconnect";
import { remoteStreamSettings, saveRemoteStreamSettings } from "./remote-stream-preference";
import { tauriRemoteWindowHost } from "./tauri-remote-window";

/** A host answer that a new try does not change: the person said no, or the host cannot take the session. */
const FINAL_REFUSALS: readonly RemoteDesktopErrorCode[] = [
  "control_declined",
  "control_not_allowed",
  "host_permissions_required",
  "session_capacity_reached",
];

const REFUSAL_TEXTS: Partial<Record<RemoteDesktopErrorCode, "remoteDesktop.declined" | "remoteDesktop.notAllowed">> = {
  control_declined: "remoteDesktop.declined",
  control_not_allowed: "remoteDesktop.notAllowed",
};

const RemoteDesktop = createSimpleContext({
  name: "Remote desktop",
  init: () => {
    const platform = usePlatform();
    const { servers, activeServer } = useServers();
    const windowHost = tauriRemoteWindowHost();
    const [remoteDesktopSessions, setRemoteDesktopSessions] = createSignal<RemoteDesktopSession[]>([]);
    const [remoteDesktopWorkspaceServerId, setRemoteDesktopWorkspaceServerId] = createSignal<string | null>(null);
    const [remoteDesktopWorkspaceVisible, setRemoteDesktopWorkspaceVisible] = createSignal(false);
    const [remoteDesktopConnectingServerId, setRemoteDesktopConnectingServerId] = createSignal<string | null>(null);
    const [remoteDesktopConnectionError, setRemoteDesktopConnectionError] = createSignal<string | null>(null);
    const [remoteDesktopConnectionErrorCode, setRemoteDesktopConnectionErrorCode] =
      createSignal<RemoteDesktopErrorCode | null>(null);
    const [remoteDesktopSessionEstablished, setRemoteDesktopSessionEstablished] = createSignal(false);
    const [remoteDesktopViewerFailed, setRemoteDesktopViewerFailed] = createSignal(false);
    const [remoteDesktopReconnect, setRemoteDesktopReconnect] = createSignal<RemoteDesktopReconnect | null>(null);
    let remoteDesktopViewerConnected = false;
    let reconnectTimer: ReturnType<typeof setTimeout> | undefined;
    let reconnectAttempting = false;
    let reconnectWaited = 0;
    let reconnectStepAt = 0;
    let workspaceServerWasAway = false;
    let remoteDesktopRestoreTarget: HTMLElement | null = null;
    let remoteDesktopConnectPromise: Promise<RemoteDesktopSession | undefined> | null = null;
    let remoteDesktopConnectionRequest = 0;

    function clearRemoteDesktopConnectionError(): void {
      setRemoteDesktopConnectionError(null);
      setRemoteDesktopConnectionErrorCode(null);
    }

    async function connectRemoteDesktop(serverId: string): Promise<RemoteDesktopConnectResult> {
      const analytics = desktopAnalytics.scope();
      try {
        const result = await remoteDesktopPort().remoteDesktop.connect({ serverId });
        if (result.status === "refused") {
          analytics.track("remote_desktop_action", {
            action: "connect",
            result: "failed",
            failure_code: result.errorCode,
          });
          return result;
        }
        const session = result.session;
        setRemoteDesktopSessions((current) => [...current.filter((item) => item.id !== session.id), session]);
        analytics.track("remote_desktop_action", {
          action: "connect",
          result: "succeeded",
          transport: session.transport,
        });
        return result;
      } catch (error) {
        analytics.track("remote_desktop_action", {
          action: "connect",
          result: "failed",
          failure_code: "connection_failed",
        });
        throw error;
      }
    }

    async function disconnectRemoteDesktop(sessionId: string): Promise<void> {
      const analytics = desktopAnalytics.scope();
      try {
        await remoteDesktopPort().remoteDesktop.disconnect(sessionId);
        setRemoteDesktopSessions((current) => current.filter((session) => session.id !== sessionId));
        analytics.track("remote_desktop_action", { action: "disconnect", result: "succeeded" });
      } catch (error) {
        analytics.track("remote_desktop_action", {
          action: "disconnect",
          result: "failed",
          failure_code: "disconnect_failed",
        });
        throw error;
      }
    }

    async function selectRemoteDesktopDisplay(serverId: string, displayId: string): Promise<void> {
      const analytics = desktopAnalytics.scope();
      try {
        await remoteDesktopPort().remoteDesktop.selectDisplay({ serverId, displayId });
        setRemoteDesktopSessions((current) =>
          current.map((session) =>
            session.serverId === serverId ? { ...session, selectedDisplayId: displayId } : session,
          ),
        );
        analytics.track("remote_desktop_action", { action: "select_display", result: "succeeded" });
      } catch (error) {
        analytics.track("remote_desktop_action", {
          action: "select_display",
          result: "failed",
          failure_code: "display_select_failed",
        });
        throw error;
      }
    }

    function latestRemoteDesktopSession(serverId: string): RemoteDesktopSession | undefined {
      return [...remoteDesktopSessions()]
        .filter((session) => session.serverId === serverId)
        .sort((left, right) => right.createdAt.localeCompare(left.createdAt))[0];
    }

    function restoreRemoteDesktopFocus(): void {
      const target = remoteDesktopRestoreTarget;
      remoteDesktopRestoreTarget = null;
      if (target?.isConnected) requestAnimationFrame(() => target.focus());
    }

    function hideRemoteDesktopWorkspace(): void {
      setRemoteDesktopWorkspaceVisible(false);
      restoreRemoteDesktopFocus();
      if (remoteDesktopViewerFailed()) void disconnectRemoteDesktopWorkspace(false).catch(() => undefined);
    }

    function reportRemoteDesktopViewerState(state: "idle" | "connecting" | "connected" | "error"): void {
      if (state === "connected") remoteDesktopViewerConnected = true;
      const serverId = remoteDesktopWorkspaceServerId();
      // A stream that was running and stops: the connection dropped or the other computer restarts.
      if (state === "error" && remoteDesktopViewerConnected && serverId) {
        beginRemoteDesktopReconnect(serverId, "drop");
        return;
      }
      reportRemoteDesktopViewerFailed(state === "error");
    }

    function stopRemoteDesktopReconnect(): void {
      if (reconnectTimer !== undefined) clearTimeout(reconnectTimer);
      reconnectTimer = undefined;
      setRemoteDesktopReconnect(null);
    }

    function scheduleRemoteDesktopReconnect(delay: number): void {
      if (reconnectTimer !== undefined) clearTimeout(reconnectTimer);
      reconnectTimer = setTimeout(() => {
        reconnectTimer = undefined;
        void attemptRemoteDesktopReconnect();
      }, delay);
    }

    /** The session is gone (the other computer restarts or the connection dropped): the viewer connects again. */
    function beginRemoteDesktopReconnect(serverId: string, fallback: "update" | "restart" | "drop"): void {
      const server = servers().find((item) => item.id === serverId);
      const running = remoteDesktopReconnect();
      if (running?.serverId === serverId) {
        const reason = reconnectReason(server, running.reason);
        if (reason !== running.reason) setRemoteDesktopReconnect({ ...running, reason });
        return;
      }
      ++remoteDesktopConnectionRequest;
      remoteDesktopConnectPromise = null;
      remoteDesktopViewerConnected = false;
      setRemoteDesktopSessionEstablished(false);
      setRemoteDesktopViewerFailed(false);
      clearRemoteDesktopConnectionError();
      setRemoteDesktopConnectingServerId(null);
      reconnectWaited = 0;
      reconnectStepAt = Date.now();
      setRemoteDesktopReconnect({
        serverId,
        reason: reconnectReason(server, fallback),
        since: reconnectStepAt,
        attempt: 0,
      });
      // The old session belongs to the run of the app that stopped: it leaves the list now, a new one comes.
      const stale = latestRemoteDesktopSession(serverId);
      if (stale) void disconnectRemoteDesktop(stale.id).catch(() => undefined);
      scheduleRemoteDesktopReconnect(reconnectDelay(0));
    }

    async function attemptRemoteDesktopReconnect(): Promise<void> {
      const state = remoteDesktopReconnect();
      if (!state || reconnectAttempting) return;
      if (remoteDesktopWorkspaceServerId() !== state.serverId) {
        stopRemoteDesktopReconnect();
        return;
      }
      const server = servers().find((item) => item.id === state.serverId);
      const at = Date.now();
      reconnectWaited += reconnectStep(at - reconnectStepAt);
      reconnectStepAt = at;
      if (reconnectWaited > reconnectLimit(state.reason)) {
        stopRemoteDesktopReconnect();
        setRemoteDesktopConnectionError(
          currentText().t("remoteDesktop.reconnectFailed", { name: server?.name ?? state.serverId }),
        );
        setRemoteDesktopConnectionErrorCode(null);
        return;
      }
      const next = { ...state, attempt: state.attempt + 1 };
      if (serverAway(server)) {
        setRemoteDesktopReconnect(next);
        scheduleRemoteDesktopReconnect(reconnectDelay(state.attempt));
        return;
      }
      const request = ++remoteDesktopConnectionRequest;
      setRemoteDesktopConnectingServerId(state.serverId);
      reconnectAttempting = true;
      const connection = startRemoteDesktopConnection(state.serverId, request);
      remoteDesktopConnectPromise = connection;
      const session = await connection.finally(() => {
        reconnectAttempting = false;
      });
      if (remoteDesktopConnectPromise === connection) remoteDesktopConnectPromise = null;
      const now = remoteDesktopReconnect();
      if (!now || now.serverId !== state.serverId || now.since !== state.since) return;
      if (session) {
        stopRemoteDesktopReconnect();
        return;
      }
      // The other computer said no, or cannot allow it: more tries would ask again. Stop and keep the error.
      const refusal = remoteDesktopConnectionErrorCode();
      if (refusal && FINAL_REFUSALS.includes(refusal)) {
        stopRemoteDesktopReconnect();
        return;
      }
      // A refused attempt while the other computer still starts: try again later, without the error.
      clearRemoteDesktopConnectionError();
      setRemoteDesktopReconnect({ ...now, attempt: next.attempt });
      scheduleRemoteDesktopReconnect(reconnectDelay(state.attempt));
    }

    function reportRemoteDesktopViewerFailed(failed: boolean): void {
      setRemoteDesktopViewerFailed(failed);
      if (failed && !remoteDesktopWorkspaceVisible()) {
        void disconnectRemoteDesktopWorkspace(false).catch(() => undefined);
      }
    }

    async function startRemoteDesktopConnection(
      serverId: string,
      request: number,
    ): Promise<RemoteDesktopSession | undefined> {
      const current = () => request === remoteDesktopConnectionRequest && remoteDesktopWorkspaceServerId() === serverId;
      try {
        const result = await connectRemoteDesktop(serverId);
        if (result.status === "refused") {
          if (current()) {
            const text = currentText();
            const name = servers().find((item) => item.id === serverId)?.name ?? serverId;
            const refusal = REFUSAL_TEXTS[result.errorCode];
            setRemoteDesktopConnectionError(
              refusal
                ? text.t(refusal, { name })
                : text.errorMessage(result.message, text.t("remoteDesktop.startFailed")),
            );
            setRemoteDesktopConnectionErrorCode(result.errorCode);
          }
          return undefined;
        }
        if (!current()) {
          await disconnectRemoteDesktop(result.session.id);
          return undefined;
        }
        setRemoteDesktopSessionEstablished(true);
        return result.session;
      } catch (error) {
        if (current()) {
          const text = currentText();
          setRemoteDesktopConnectionError(text.errorMessage(error, text.t("remoteDesktop.startFailed")));
          setRemoteDesktopConnectionErrorCode(null);
        }
        return undefined;
      } finally {
        if (request === remoteDesktopConnectionRequest) setRemoteDesktopConnectingServerId(null);
      }
    }

    async function openRemoteDesktopWorkspace(serverId: string, trigger: HTMLElement): Promise<void> {
      const server = servers().find((item) => item.id === serverId);
      const existingSession = latestRemoteDesktopSession(serverId);
      const reconnecting = remoteDesktopReconnect()?.serverId === serverId;
      if (
        server?.kind !== "remote" ||
        !serverSupportsCapability(server, "remote-desktop") ||
        (!existingSession && !reconnecting && server.state !== "online")
      ) {
        return;
      }
      if (windowHost && (await windowHost.focus(serverId))) return;
      if (!reconnecting) stopRemoteDesktopReconnect();

      remoteDesktopRestoreTarget = trigger;
      if (remoteDesktopWorkspaceServerId() !== serverId) setRemoteDesktopViewerFailed(false);
      setRemoteDesktopWorkspaceServerId(serverId);
      setRemoteDesktopWorkspaceVisible(true);
      clearRemoteDesktopConnectionError();
      if (existingSession) {
        setRemoteDesktopSessionEstablished(true);
        return;
      }
      if (reconnecting) return;
      remoteDesktopViewerConnected = false;
      if (remoteDesktopConnectPromise && remoteDesktopConnectingServerId() === serverId) {
        await remoteDesktopConnectPromise;
        return;
      }

      const request = ++remoteDesktopConnectionRequest;
      setRemoteDesktopSessionEstablished(false);
      setRemoteDesktopConnectingServerId(serverId);
      const connection = startRemoteDesktopConnection(serverId, request);
      remoteDesktopConnectPromise = connection;
      await connection;
      if (remoteDesktopConnectPromise === connection) remoteDesktopConnectPromise = null;
    }

    async function retryRemoteDesktopWorkspace(): Promise<void> {
      const serverId = remoteDesktopWorkspaceServerId();
      if (!serverId) return;
      stopRemoteDesktopReconnect();
      remoteDesktopViewerConnected = false;
      const existingSession = latestRemoteDesktopSession(serverId);
      const request = ++remoteDesktopConnectionRequest;
      clearRemoteDesktopConnectionError();
      setRemoteDesktopSessionEstablished(false);
      setRemoteDesktopViewerFailed(false);
      setRemoteDesktopConnectingServerId(serverId);
      if (existingSession) await disconnectRemoteDesktop(existingSession.id);
      const connection = startRemoteDesktopConnection(serverId, request);
      remoteDesktopConnectPromise = connection;
      await connection;
      if (remoteDesktopConnectPromise === connection) remoteDesktopConnectPromise = null;
    }

    async function disconnectRemoteDesktopWorkspace(restoreFocus = true): Promise<void> {
      const serverId = remoteDesktopWorkspaceServerId();
      if (!serverId) return;
      stopRemoteDesktopReconnect();
      remoteDesktopViewerConnected = false;
      const request = ++remoteDesktopConnectionRequest;
      clearRemoteDesktopConnectionError();
      setRemoteDesktopSessionEstablished(false);
      setRemoteDesktopViewerFailed(false);
      const session = latestRemoteDesktopSession(serverId);
      if (session) await disconnectRemoteDesktop(session.id);
      else await remoteDesktopConnectPromise;
      if (request !== remoteDesktopConnectionRequest) return;
      remoteDesktopConnectPromise = null;
      setRemoteDesktopConnectingServerId(null);
      setRemoteDesktopWorkspaceVisible(false);
      setRemoteDesktopWorkspaceServerId(null);
      if (restoreFocus) restoreRemoteDesktopFocus();
      else remoteDesktopRestoreTarget = null;
    }
    async function releaseRemoteDesktop(serverId: string): Promise<void> {
      if (remoteDesktopWorkspaceServerId() === serverId) await disconnectRemoteDesktopWorkspace();
      const left = latestRemoteDesktopSession(serverId);
      if (left) await disconnectRemoteDesktop(left.id);
    }

    async function takeRemoteDesktop(serverId: string): Promise<void> {
      const sessions = await remoteDesktopPort().remoteDesktop.list();
      setRemoteDesktopSessions(sessions);
      for (const session of sessions.filter((item) => item.serverId === serverId))
        await disconnectRemoteDesktop(session.id);
      flush();
      await openRemoteDesktopWorkspace(serverId, document.body);
    }

    async function openRemoteDesktopWindow(serverId: string): Promise<void> {
      if (!windowHost) return;
      const name = servers().find((server) => server.id === serverId)?.name ?? serverId;
      try {
        if ((await windowHost.open(serverId, name)) !== "ready") return;
        await releaseRemoteDesktop(serverId);
        await windowHost.start(serverId);
      } catch (error) {
        actionToast.error(currentText().t("remoteDesktop.window.openError", { name }), {
          error,
          report: { operation: "team", source: "action", cause_code: classifyFailure(error) },
        });
      }
    }

    async function changeRemoteStreamSettings(serverId: string, settings: RemoteStreamSettings): Promise<void> {
      const before = remoteStreamSettings(serverId);
      saveRemoteStreamSettings(serverId, settings);
      if (sameRemoteStream(before, settings)) return;
      if (remoteDesktopWorkspaceServerId() === serverId && latestRemoteDesktopSession(serverId)) {
        await retryRemoteDesktopWorkspace();
      }
    }

    const activeRemoteDesktopSession = createMemo(() => {
      const server = activeServer();
      return server ? latestRemoteDesktopSession(server.id) : undefined;
    });
    const remoteDesktopWorkspaceServer = createMemo(() => {
      const serverId = remoteDesktopWorkspaceServerId();
      return serverId ? servers().find((server) => server.id === serverId) : undefined;
    });
    const remoteDesktopWorkspaceSession = createMemo(() => {
      const serverId = remoteDesktopWorkspaceServerId();
      return serverId ? latestRemoteDesktopSession(serverId) : undefined;
    });

    // The other computer went away (restart, update, lost connection) while its desktop was open: connect again when
    // it is back. A server that comes back online gets the next attempt at once.
    createEffect(
      () => {
        const server = remoteDesktopWorkspaceServer();
        return {
          serverId: remoteDesktopWorkspaceServerId(),
          away: serverAway(server),
          restarting: server?.hostRestart?.state === "restarting",
          established: remoteDesktopSessionEstablished(),
        };
      },
      ({ serverId, away, restarting, established }) => {
        const cameBack = workspaceServerWasAway && !away;
        workspaceServerWasAway = away;
        if (!serverId) return;
        const running = untrack(remoteDesktopReconnect);
        if (running && running.serverId !== serverId) {
          stopRemoteDesktopReconnect();
          return;
        }
        if (away && (established || running)) {
          beginRemoteDesktopReconnect(serverId, restarting ? "restart" : "drop");
          return;
        }
        if (cameBack && running && !reconnectAttempting) scheduleRemoteDesktopReconnect(300);
      },
    );

    const remoteDesktopReconnectReason = createMemo(() => {
      const running = remoteDesktopReconnect();
      return running && running.serverId === remoteDesktopWorkspaceServerId() ? running.reason : null;
    });

    createEffect(
      () => remoteDesktopWorkspaceVisible(),
      (visible) => {
        const frame = platform.appFrame();
        if (frame) frame.inert = visible;
      },
    );

    createEffect(
      () => {
        const serverId = remoteDesktopWorkspaceServerId();
        return {
          serverId,
          established: remoteDesktopSessionEstablished(),
          sessionExists: serverId ? Boolean(latestRemoteDesktopSession(serverId)) : false,
          connectingServerId: remoteDesktopConnectingServerId(),
        };
      },
      ({ serverId, established, sessionExists, connectingServerId }) => {
        if (serverId && established && !sessionExists && connectingServerId !== serverId) {
          setRemoteDesktopSessionEstablished(false);
          setRemoteDesktopWorkspaceVisible(false);
          setRemoteDesktopWorkspaceServerId(null);
          restoreRemoteDesktopFocus();
        }
      },
    );

    onSettled(() =>
      windowHost?.onReturn(
        (serverId) => void openRemoteDesktopWorkspace(serverId, document.body).catch(() => undefined),
      ),
    );

    onSettled(() => {
      if (platform.landingPreview) return;
      const unsubscribe = remoteDesktopPort().remoteDesktop.onEvent((sessions) =>
        flush(() => setRemoteDesktopSessions(sessions)),
      );
      void remoteDesktopPort()
        .remoteDesktop.list()
        .then(setRemoteDesktopSessions)
        .catch(() => undefined);
      return unsubscribe;
    });

    return {
      activeRemoteDesktopSession,
      remoteDesktopWorkspaceServer,
      remoteDesktopWorkspaceSession,
      remoteDesktopWorkspaceVisible,
      remoteDesktopConnectingServerId,
      remoteDesktopConnectionError,
      remoteDesktopConnectionErrorCode,
      openRemoteDesktopWorkspace,
      openRemoteDesktopWindow: windowHost ? openRemoteDesktopWindow : undefined,
      takeRemoteDesktop,
      hideRemoteDesktopWorkspace,
      reportRemoteDesktopViewerFailed,
      reportRemoteDesktopViewerState,
      remoteDesktopReconnectReason,
      retryRemoteDesktopWorkspace,
      disconnectRemoteDesktopWorkspace,
      selectRemoteDesktopDisplay,
      changeRemoteStreamSettings,
    };
  },
});

export const RemoteDesktopProvider = RemoteDesktop.provider;
export const useRemoteDesktop = RemoteDesktop.use;
