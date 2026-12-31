import { REMOTE_TOOLS_ACCESS_LEVELS, type RemoteToolsAccess, type RemoteToolsPolicy } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import { Alert, AlertContent, AlertDescription, ItemGroup } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createStore, onSettled, Show } from "solid-js";
import { RemoteAccessSelectItem } from "./RemoteAccessSelectItem";
import { remoteToolsPort } from "./remote-tools-access";

interface PolicyState {
  policy: RemoteToolsPolicy | null;
  busy: boolean;
  error: string | null;
}

export function RemoteToolsPolicySection(props: { menuMount: HTMLElement | undefined }) {
  const { t, errorMessage } = useText();
  const [state, setState] = createStore<PolicyState>({ policy: null, busy: false, error: null });

  async function run(request: Promise<RemoteToolsPolicy> | undefined, fallback: AppTextKey): Promise<void> {
    if (!request) return;
    setState((draft) => {
      draft.busy = true;
      draft.error = null;
    });
    try {
      const policy = await request;
      setState((draft) => {
        draft.policy = policy;
      });
    } catch (error) {
      setState((draft) => {
        draft.error = errorMessage(error, t(fallback));
      });
    } finally {
      setState((draft) => {
        draft.busy = false;
      });
    }
  }

  onSettled(() => {
    void run(remoteToolsPort()?.getPolicy(), "server.tools.policyLoadFailed");
  });

  const save = (access: RemoteToolsAccess) =>
    void run(remoteToolsPort()?.setPolicy({ access }), "server.tools.policySaveFailed");

  return (
    <>
      <Show when={state.error}>
        <Alert tone="warning" role="alert">
          <AlertContent>
            <AlertDescription>{state.error}</AlertDescription>
          </AlertContent>
        </Alert>
      </Show>
      <Show when={state.policy}>
        {(policy) => (
          <ItemGroup class="settings-modal-card">
            <RemoteAccessSelectItem
              labelId="server-settings-remote-tools-access-label"
              label={t("server.tools.accessLabel")}
              description={t("server.tools.accessDescription")}
              levels={REMOTE_TOOLS_ACCESS_LEVELS}
              access={policy().access}
              disabled={state.busy}
              menuMount={props.menuMount}
              onChange={save}
            />
          </ItemGroup>
        )}
      </Show>
    </>
  );
}
