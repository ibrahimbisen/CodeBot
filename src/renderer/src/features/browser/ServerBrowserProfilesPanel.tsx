import type { AgentSummary } from "@codebot/contracts/ipc";
import { LoadFailed } from "@codebot/ui/components/LoadFailed";
import { BrowserProfilesPanel } from "@codebot/ui/features/browser/BrowserProfilesPanel";
import type { BrowserProfileProxies } from "@codebot/ui/features/browser/BrowserProxies";
import { useText } from "@codebot/ui/text";
import { createEffect, createSignal, Show } from "solid-js";
import { actionToast } from "../../action-toast";
import type { BrowserProfilesStore } from "./stores/browser-profiles-store";

export interface ServerBrowserProfilesOptions {
  store: Omit<BrowserProfilesStore, "assign">;
  listAgents: () => Promise<readonly Pick<AgentSummary, "id" | "name">[]>;
}

export function ServerBrowserProfilesPanel(
  props: ServerBrowserProfilesOptions & { menuMount: HTMLElement | undefined },
) {
  const { t, errorMessage } = useText();
  const [agentNames, setAgentNames] = createSignal<ReadonlyMap<string, string>>(new Map());
  const [loadError, setLoadError] = createSignal<string | null>(null);
  let request = 0;
  const load = (store: ServerBrowserProfilesOptions["store"], current: number) => {
    store.refresh().then(
      () => {
        if (current === request) setLoadError(null);
      },
      (error: unknown) => {
        if (current !== request) return;
        const message = errorMessage(error, t("browser.profiles.loadFailed"));
        if (store.state.profiles) actionToast.error(message);
        else setLoadError(message);
      },
    );
  };
  createEffect(
    () => props.store,
    (store) => {
      const current = ++request;
      setAgentNames(new Map());
      setLoadError(null);
      load(store, current);
      props.listAgents().then(
        (agents) => {
          if (current === request) setAgentNames(new Map(agents.map((agent) => [agent.id, agent.name])));
        },
        () => undefined,
      );
      return store.follow();
    },
  );
  const proxies = (): BrowserProfileProxies | undefined => {
    const list = props.store.state.proxies;
    if (!list) return undefined;
    return {
      list,
      computers: props.store.state.computers ?? [],
      sharing: props.store.state.sharing,
      onSave: props.store.saveProxy,
      onDelete: props.store.removeProxy,
      onSetProfileProxy: props.store.setProfileProxy,
      onSetSharing: props.store.setSharing,
    };
  };
  const missing = () => (props.store.state.profiles ? null : loadError());
  return (
    <Show
      when={missing()}
      fallback={
        <BrowserProfilesPanel
          profiles={props.store.state.profiles}
          sharedAgentCount={props.store.state.sharedAgentIds?.length}
          agentName={(agentId) => agentNames().get(agentId)}
          onCreate={async (name) => {
            await props.store.create(name);
          }}
          onRename={props.store.rename}
          onRecolor={props.store.recolor}
          onClear={props.store.clear}
          onDelete={props.store.remove}
          menuMount={props.menuMount}
          proxies={proxies()}
        />
      }
    >
      {(message) => (
        <LoadFailed
          title={t("browser.profiles.loadFailedTitle")}
          description={message()}
          onRetry={() => load(props.store, request)}
        />
      )}
    </Show>
  );
}
