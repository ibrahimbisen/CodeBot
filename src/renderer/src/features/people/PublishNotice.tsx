import { Alert, AlertContent, AlertDescription, AlertTitle, Button } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createStore, Show } from "solid-js";
import { useServerSettings } from "../servers/server-settings";
import { useServers } from "../servers/servers-context";

export function useServerPublished(): () => boolean {
  const { activeServer, hostStatus } = useServers();
  return () => {
    const server = activeServer();
    if (!server) return false;
    return server.kind === "local" ? hostStatus().phase === "online" : server.state === "online";
  };
}

export function PublishNotice() {
  const { t, errorMessage } = useText();
  const { activeServer } = useServers();
  const { publishLocalServer } = useServerSettings();
  const published = useServerPublished();
  const [state, setState] = createStore<{ pending: boolean; error: string | null }>({ pending: false, error: null });
  async function publish(): Promise<void> {
    setState((draft) => {
      Object.assign(draft, { pending: true, error: null });
    });
    let error: string | null = null;
    try {
      await publishLocalServer();
    } catch (cause) {
      error = errorMessage(cause, t("server.settings.publishFailed"));
    }
    setState((draft) => {
      Object.assign(draft, { pending: false, error });
    });
  }
  return (
    <Show when={!published()}>
      <Alert class="person-publish-notice" tone={state.error ? "danger" : "warning"} role="alert">
        <AlertContent>
          <Show
            when={activeServer()?.kind === "local"}
            fallback={<AlertDescription>{t("people.publish.offline")}</AlertDescription>}
          >
            <AlertTitle>{t("people.publish.title")}</AlertTitle>
            <AlertDescription>{state.error ?? t("people.publish.description")}</AlertDescription>
          </Show>
        </AlertContent>
        <Show when={activeServer()?.kind === "local"}>
          <Button type="button" size="sm" loading={state.pending} onClick={() => void publish()}>
            {t("people.publish.action")}
          </Button>
        </Show>
      </Alert>
    </Show>
  );
}
