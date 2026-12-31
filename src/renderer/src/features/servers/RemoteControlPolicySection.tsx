import { REMOTE_CONTROL_ACCESS_LEVELS, type RemoteControlPolicy } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import {
  Alert,
  AlertContent,
  AlertDescription,
  Button,
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemTitle,
  SwitchField,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createStore, onSettled, Show } from "solid-js";
import { LockedScreenAccessField } from "./LockedScreenAccessField";
import { LoginWindowAccessField } from "./LoginWindowAccessField";
import { RemoteAccessSelectItem } from "./RemoteAccessSelectItem";
import { serversPort } from "./servers-port";

interface PolicyState {
  policy: RemoteControlPolicy | null;
  busy: boolean;
  error: string | null;
}

export function RemoteControlPolicySection(props: { activeSessions: number; menuMount: HTMLElement | undefined }) {
  const { t, errorMessage } = useText();
  const [state, setState] = createStore<PolicyState>({ policy: null, busy: false, error: null });

  onSettled(() => {
    serversPort()
      .host.getRemoteControlPolicy()
      .then(
        (policy) =>
          setState((draft) => {
            draft.policy = policy;
          }),
        (error: unknown) =>
          setState((draft) => {
            draft.error = errorMessage(error, t("server.desktop.policyLoadFailed"));
          }),
      );
  });

  async function run(action: () => Promise<void>, fallback: AppTextKey): Promise<void> {
    setState((draft) => {
      draft.busy = true;
      draft.error = null;
    });
    try {
      await action();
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

  function save(change: Partial<RemoteControlPolicy>): void {
    const current = state.policy;
    if (!current) return;
    void run(async () => {
      const saved = await serversPort().host.setRemoteControlPolicy({ ...current, ...change });
      setState((draft) => {
        draft.policy = saved;
      });
    }, "server.desktop.policySaveFailed");
  }

  return (
    <>
      <Show when={state.error}>
        <Alert tone="warning" role="alert">
          <AlertContent>
            <AlertDescription>{state.error}</AlertDescription>
          </AlertContent>
        </Alert>
      </Show>
      <ItemGroup class="settings-modal-card">
        <Show when={state.policy}>
          {(policy) => (
            <>
              <RemoteAccessSelectItem
                labelId="server-settings-remote-control-access-label"
                label={t("server.desktop.accessLabel")}
                description={t("server.desktop.accessDescription")}
                levels={REMOTE_CONTROL_ACCESS_LEVELS}
                access={policy().access}
                disabled={state.busy}
                menuMount={props.menuMount}
                onChange={(access) => save({ access })}
              />
              <SwitchField
                checked={policy().askOnHost}
                disabled={state.busy}
                onChange={(askOnHost) => save({ askOnHost })}
                label={t("server.desktop.askLabel")}
                description={t("server.desktop.askDescription")}
              />
              <LockedScreenAccessField />
              <LoginWindowAccessField />
            </>
          )}
        </Show>
        <Show when={props.activeSessions > 0}>
          <Item>
            <ItemContent>
              <ItemTitle>{t("server.desktop.activeTitle", { active: props.activeSessions })}</ItemTitle>
              <ItemDescription>{t("server.desktop.activeDescription")}</ItemDescription>
            </ItemContent>
            <ItemActions>
              <Button
                type="button"
                size="sm"
                variant="destructive"
                disabled={state.busy}
                onClick={() =>
                  void run(async () => {
                    await serversPort().host.stopRemoteControl();
                  }, "server.desktop.stopFailed")
                }
              >
                {t("server.desktop.stopAll")}
              </Button>
            </ItemActions>
          </Item>
        </Show>
      </ItemGroup>
    </>
  );
}
