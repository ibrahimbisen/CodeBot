import type { ServerClaim } from "@codebot/contracts/hosted-servers";
import type { ServerSummary } from "@codebot/contracts/ipc";
import type { InstallServerStep } from "@codebot/ui/features/servers/InstallServerDialog";
import { createMemo, createStore, Loading, onCleanup, onSettled, Show, untrack } from "solid-js";
import { InstallServerDialog } from "../../lazy-views";

const NEW_SERVER_CHECK_MS = 5_000;

export interface InstallServerOverlayProps {
  open: boolean;
  servers: readonly ServerSummary[];
  createClaim: () => Promise<ServerClaim>;
  refreshServers: () => Promise<unknown>;
  retryConnection: (serverId: string) => Promise<unknown>;
  onOpenServer: (serverId: string) => void;
  onClose: () => void;
}

export function InstallServerOverlay(props: InstallServerOverlayProps) {
  return (
    <Show when={props.open}>
      <Loading>
        <InstallServerSession {...props} />
      </Loading>
    </Show>
  );
}

interface InstallServerState {
  step: "making" | "waiting" | "expired" | "failed";
  claim: ServerClaim | null;
  error: unknown;
  knownIds: readonly string[];
}

function InstallServerSession(props: InstallServerOverlayProps) {
  const [state, setState] = createStore<InstallServerState>({
    step: "making",
    claim: null,
    error: null,
    knownIds: [],
  });
  let request = 0;
  let expiry: number | undefined;
  onCleanup(() => {
    request += 1;
    window.clearTimeout(expiry);
  });

  async function newCommand(): Promise<void> {
    const current = ++request;
    window.clearTimeout(expiry);
    const knownIds = untrack(() => props.servers.map((server) => server.id));
    setState((draft) => {
      draft.step = "making";
      draft.claim = null;
      draft.error = null;
      draft.knownIds = knownIds;
    });
    try {
      const claim = await props.createClaim();
      if (current !== request) return;
      setState((draft) => {
        draft.step = "waiting";
        draft.claim = claim;
      });
      expiry = window.setTimeout(
        () => {
          if (current !== request) return;
          setState((draft) => {
            draft.step = "expired";
          });
        },
        Math.max(0, claim.expiresAt - Date.now()),
      );
    } catch (error) {
      if (current !== request) return;
      setState((draft) => {
        draft.step = "failed";
        draft.error = error;
      });
    }
  }

  onSettled(() => {
    void newCommand();
  });

  const newServer = createMemo(() => {
    if (state.step !== "waiting" && state.step !== "expired") return undefined;
    const known = new Set(state.knownIds);
    return props.servers.find((server) => server.kind === "remote" && !known.has(server.id));
  });

  onSettled(() => {
    let busy = false;
    const timer = window.setInterval(() => {
      if (busy) return;
      const step = untrack(() => state.step);
      if (step !== "waiting" && step !== "expired") return;
      const server = untrack(newServer);
      if (server?.state === "online") return;
      busy = true;
      const work =
        server && server.issue?.retryable === true ? props.retryConnection(server.id) : props.refreshServers();
      work
        .catch(() => undefined)
        .finally(() => {
          busy = false;
        });
    }, NEW_SERVER_CHECK_MS);
    return () => window.clearInterval(timer);
  });

  function step(): InstallServerStep {
    const server = newServer();
    if (!server) return state.step;
    return server.state === "online" ? "connected" : "starting";
  }

  return (
    <InstallServerDialog
      step={step()}
      claim={state.claim}
      serverName={newServer()?.name ?? null}
      error={state.error}
      onNewCommand={() => void newCommand()}
      onOpenServer={() => {
        const server = newServer();
        if (!server) return;
        props.onClose();
        props.onOpenServer(server.id);
      }}
      onClose={props.onClose}
    />
  );
}
