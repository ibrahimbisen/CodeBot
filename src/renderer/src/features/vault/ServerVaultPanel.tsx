import { Spinner } from "@codebot/ui";
import { LoadFailed } from "@codebot/ui/components/LoadFailed";
import type { SettingsCrumb } from "@codebot/ui/features/settings/SettingsDialogShell";
import { type VaultAgentChoice, VaultPanel } from "@codebot/ui/features/vault/VaultPanel";
import { useText } from "@codebot/ui/text";
import { createEffect, createSignal, onSettled, Show } from "solid-js";
import { actionToast } from "../../action-toast";
import { writeClipboardText } from "../../clipboard";
import type { VaultStore } from "./stores/vault-store";

type VaultAgent = VaultAgentChoice;

export interface ServerVaultOptions {
  store: VaultStore;
  apiKeys: boolean;
  twoStep: boolean;
  listAgents?: (() => Promise<readonly VaultAgent[]>) | undefined;
}

export function ServerVaultPanel(
  props: ServerVaultOptions & {
    menuMount: HTMLElement | undefined;
    onDetailChange?: ((detail: SettingsCrumb | null) => void) | undefined;
  },
) {
  const { t, errorMessage } = useText();
  const [agents, setAgents] = createSignal<readonly VaultAgent[]>([]);
  const [loadError, setLoadError] = createSignal<string | null>(null);
  let request = 0;
  createEffect(
    () => props.listAgents,
    (listAgents) => {
      const current = ++request;
      setAgents([]);
      listAgents?.().then(
        (list) => {
          if (current === request) setAgents(list);
        },
        () => undefined,
      );
    },
  );
  const load = () => {
    props.store.refresh().then(
      () => setLoadError(null),
      (error: unknown) => {
        const message = errorMessage(error, t("vault.loadFailed"));
        if (props.store.state.vault) actionToast.error(message);
        else setLoadError(message);
      },
    );
  };
  onSettled(() => {
    const unsubscribe = props.store.subscribe();
    load();
    return () => {
      unsubscribe();
    };
  });
  const onCodes = () => (props.twoStep ? props.store.codes : undefined);
  return (
    <Show
      when={props.store.state.vault}
      fallback={
        <Show
          when={loadError()}
          fallback={
            <div class="server-settings-loading">
              <Spinner label={t("common.loading")} />
            </div>
          }
        >
          {(message) => <LoadFailed title={t("vault.loadFailedTitle")} description={message()} onRetry={load} />}
        </Show>
      }
    >
      {(vault) => (
        <VaultPanel
          state={vault()}
          apiKeys={props.apiKeys}
          agents={agents()}
          onCodes={onCodes()}
          onSave={props.store.save}
          onDelete={props.store.remove}
          onReveal={props.store.reveal}
          onCopy={async (request) => {
            await props.store.copy(request);
            actionToast.success(t("vault.copied"));
          }}
          onCopyText={async (value) => {
            await writeClipboardText(value);
            actionToast.success(t("vault.copied"));
          }}
          onImportCsv={props.store.importCsv}
          onReset={props.store.reset}
          menuMount={props.menuMount}
          onDetailChange={props.onDetailChange}
        />
      )}
    </Show>
  );
}
