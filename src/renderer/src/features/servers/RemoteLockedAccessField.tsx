import type { RemoteLockedAccess, ServerSummary } from "@codebot/contracts/ipc";
import { Button, Item, ItemActions, ItemContent, ItemDescription, ItemGroup, SwitchField } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createStore, onSettled, Show } from "solid-js";
import { serversPort } from "./servers-port";

interface FieldState {
  access: RemoteLockedAccess | null;
  confirming: boolean;
  busy: boolean;
  error: string | null;
}

/** The remote desktop switch of a joined Mac (access when it is locked) or Linux computer (its screen), for its owner. */
export function RemoteLockedAccessField(props: { server: ServerSummary }) {
  const { t, errorMessage } = useText();
  const [state, setState] = createStore<FieldState>({ access: null, confirming: false, busy: false, error: null });
  const name = () => props.server.name;

  onSettled(() => {
    serversPort()
      .remoteDesktop.getLockedAccess(props.server.id)
      .then(
        (access) =>
          setState((draft) => {
            draft.access = access;
          }),
        () =>
          setState((draft) => {
            draft.error = t("server.desktop.lockedRemoteUnavailable", { name: name() });
          }),
      );
  });

  async function change(enabled: boolean): Promise<void> {
    setState((draft) => {
      draft.busy = true;
      draft.confirming = false;
      draft.error = null;
    });
    try {
      const access = await serversPort().remoteDesktop.setLockedAccess({ serverId: props.server.id, enabled });
      setState((draft) => {
        draft.access = access;
      });
    } catch (error) {
      setState((draft) => {
        draft.error = errorMessage(error, t("server.desktop.lockedSaveFailed"));
      });
    } finally {
      setState((draft) => {
        draft.busy = false;
      });
    }
  }

  /** What a person at that Mac must allow first. */
  const missing = () => {
    const access = state.access;
    if (access?.state !== "off") return null;
    if (!access.screenRecording) return t("error.remote.lockedAccessNoScreenRecording");
    if (!access.accessibility) return t("error.remote.lockedAccessNoAccessibility");
    return null;
  };
  // Windows asks for an administrator at the PC, so it cannot be changed from here.
  const shown = () => {
    const access = state.access;
    if (!access || access.state === "unsupported") return null;
    return access.platform === "darwin" || access.platform === "linux" ? access : null;
  };
  const linux = () => state.access?.platform === "linux";

  return (
    <Show when={shown() || state.error}>
      <ItemGroup class="settings-modal-card">
        <Show when={state.error}>
          {(message) => (
            <Item>
              <ItemContent>
                <ItemDescription role="alert">{message()}</ItemDescription>
              </ItemContent>
            </Item>
          )}
        </Show>
        <Show when={shown()}>
          {(access) => (
            <>
              <SwitchField
                checked={access().state !== "off"}
                disabled={state.busy || missing() !== null}
                onChange={(enabled) => {
                  if (!enabled) void change(false);
                  else
                    setState((draft) => {
                      draft.confirming = true;
                    });
                }}
                label={t(linux() ? "server.desktop.linuxShareLabel" : "server.desktop.lockedLabel")}
                description={t(
                  linux() ? "server.desktop.linuxShareRemoteDescription" : "server.desktop.lockedRemoteDescription",
                  { name: name() },
                )}
              />
              <Show when={missing()}>
                {(message) => (
                  <Item>
                    <ItemContent>
                      <ItemDescription>{message()}</ItemDescription>
                    </ItemContent>
                  </Item>
                )}
              </Show>
              <Show when={state.confirming}>
                <Item>
                  <ItemContent>
                    <ItemDescription>
                      {t(linux() ? "server.desktop.linuxShareRemoteConfirm" : "server.desktop.lockedRemoteConfirm", {
                        name: name(),
                      })}
                    </ItemDescription>
                  </ItemContent>
                  <ItemActions>
                    <Button type="button" size="sm" disabled={state.busy} onClick={() => void change(true)}>
                      {t("server.desktop.lockedRemoteAllow")}
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      onClick={() =>
                        setState((draft) => {
                          draft.confirming = false;
                        })
                      }
                    >
                      {t("common.cancel")}
                    </Button>
                  </ItemActions>
                </Item>
              </Show>
            </>
          )}
        </Show>
      </ItemGroup>
    </Show>
  );
}
