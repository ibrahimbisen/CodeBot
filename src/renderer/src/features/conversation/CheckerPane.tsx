import type { AgentCheckerList, ServerSummary } from "@codebot/contracts/ipc";
import { AGENT_CHECKER_CAPABILITY } from "@codebot/contracts/team-protocol/agent-checker-v1";
import { CheckerPanel } from "@codebot/ui/features/conversation/CheckerPanel";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createEffect, createStore } from "solid-js";
import { serverSupportsCapability } from "../servers/server-capabilities";

const REFRESH_MS = 3_000;

export interface CheckerPaneProps {
  agentId: string;
  agentName: string;
  server: ServerSummary | undefined;
  onClosePanel: () => void;
  resizer?: JSX.Element;
}

export default function CheckerPane(props: CheckerPaneProps) {
  const { t, errorMessage } = useText();
  const [view, setView] = createStore<AgentCheckerList & { now: number; error: string | null; busy: boolean }>({
    checkers: [],
    now: Date.now(),
    error: null,
    busy: false,
  });
  const unsupported = () =>
    props.server?.kind === "remote" && !serverSupportsCapability(props.server, AGENT_CHECKER_CAPABILITY)
      ? t("error.team.checkerUnsupported")
      : null;
  let request = 0;

  function show(list: AgentCheckerList, error: string | null) {
    setView((state) => {
      state.checkers = list.checkers;
      state.now = Date.now();
      state.error = error;
      state.busy = false;
    });
  }

  function fail(error: unknown, fallback: string) {
    setView((state) => {
      state.error = errorMessage(error, fallback);
      state.busy = false;
    });
  }

  createEffect(
    () => ({ agentId: props.agentId, serverId: props.server?.id, off: unsupported() !== null }),
    ({ agentId, serverId, off }) => {
      show({ checkers: [] }, null);
      if (off) return;
      let failing = false;
      const load = () => {
        const own = ++request;
        window.codebot.agent.listCheckers({ agentId }, serverId).then(
          (list) => {
            if (own !== request) return;
            setView((state) => {
              state.checkers = list.checkers;
              state.now = Date.now();
              if (failing) state.error = null;
            });
            failing = false;
          },
          (error: unknown) => {
            if (own !== request) return;
            failing = true;
            fail(error, t("conversation.checker.loadFailed"));
          },
        );
      };
      load();
      const timer = window.setInterval(load, REFRESH_MS);
      return () => {
        request += 1;
        window.clearInterval(timer);
      };
    },
  );

  function change(work: Promise<AgentCheckerList>, fallback: string) {
    const own = ++request;
    setView((state) => {
      state.busy = true;
      state.error = null;
    });
    work.then(
      (list) => {
        if (own === request) show(list, null);
      },
      (error: unknown) => {
        if (own === request) fail(error, fallback);
      },
    );
  }

  return (
    <CheckerPanel
      agentName={props.agentName}
      checkers={view.checkers}
      now={view.now}
      error={view.error}
      busy={view.busy}
      unsupported={unsupported()}
      resizer={props.resizer}
      onClosePanel={props.onClosePanel}
      onStart={(draft) =>
        change(
          window.codebot.agent.startChecker({ agentId: props.agentId, ...draft }, props.server?.id),
          t("conversation.checker.startFailed"),
        )
      }
      onControl={(checkerId, action) =>
        change(
          window.codebot.agent.controlChecker({ agentId: props.agentId, checkerId, action }, props.server?.id),
          t("conversation.checker.changeFailed"),
        )
      }
    />
  );
}
