import type { LockedScreenAccessStatus } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import { Button, Item, ItemActions, ItemContent, ItemDescription, SwitchField } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createStore, Match, onSettled, Show, Switch } from "solid-js";
import { serversPort } from "./servers-port";

interface LockedScreenAccessState {
  status: LockedScreenAccessStatus | null;
  busy: boolean;
  error: string | null;
}

function descriptionKey(status: LockedScreenAccessStatus): AppTextKey {
  if (status.platform === "linux") return "server.desktop.linuxShareDescription";
  return status.platform === "win32"
    ? "server.desktop.lockedDescriptionWindows"
    : "server.desktop.lockedDescriptionMac";
}

/** A Linux computer has no lock screen part: its switch is about its screen at all. */
function labelKey(status: LockedScreenAccessStatus): AppTextKey {
  return status.platform === "linux" ? "server.desktop.linuxShareLabel" : "server.desktop.lockedLabel";
}

export function LockedScreenAccessField() {
  const { t, errorMessage } = useText();
  const [state, setState] = createStore<LockedScreenAccessState>({ status: null, busy: false, error: null });

  onSettled(() => {
    serversPort()
      .host.getLockedScreenAccess()
      .then(
        (status) =>
          setState((draft) => {
            draft.status = status;
          }),
        (error: unknown) =>
          setState((draft) => {
            draft.error = errorMessage(error, t("server.desktop.lockedLoadFailed"));
          }),
      );
  });

  async function change(enabled: boolean, beforeSignIn?: boolean): Promise<void> {
    setState((draft) => {
      draft.busy = true;
      draft.error = null;
    });
    try {
      const status = await serversPort().host.setLockedScreenAccess(
        beforeSignIn === undefined ? { enabled } : { enabled, beforeSignIn },
      );
      setState((draft) => {
        draft.status = status;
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

  return (
    <>
      <Show when={state.error}>
        {(message) => (
          <Item>
            <ItemContent>
              <ItemDescription role="alert">{message()}</ItemDescription>
            </ItemContent>
          </Item>
        )}
      </Show>
      <Show when={state.status}>
        {(status) => (
          <Switch>
            <Match when={status().state !== "unsupported"}>
              <SwitchField
                checked={status().state !== "off"}
                disabled={state.busy}
                onChange={(enabled) => void change(enabled)}
                label={t(labelKey(status()))}
                description={t(descriptionKey(status()))}
              />
              <Show when={status().state === "update"}>
                <Item>
                  <ItemContent>
                    <ItemDescription>
                      {t(
                        status().platform === "win32"
                          ? "server.desktop.lockedUpdateWindows"
                          : "server.desktop.lockedUpdate",
                      )}
                    </ItemDescription>
                  </ItemContent>
                  <ItemActions>
                    <Button type="button" size="sm" disabled={state.busy} onClick={() => void change(true)}>
                      {t("server.desktop.lockedUpdateAction")}
                    </Button>
                  </ItemActions>
                </Item>
              </Show>
              <Show when={status().state !== "off" && status().beforeSignIn}>
                {(before) => (
                  <Show when={before().state !== "unsupported"}>
                    <SwitchField
                      checked={before().state !== "off"}
                      disabled={state.busy}
                      onChange={(beforeSignIn) => void change(true, beforeSignIn)}
                      label={t("server.desktop.beforeSignInLabel")}
                      description={t(
                        status().platform === "linux"
                          ? "server.desktop.beforeSignInDescriptionLinux"
                          : "server.desktop.beforeSignInDescriptionWindows",
                      )}
                    />
                    <Show when={status().platform === "win32" && before().state !== "off"}>
                      <Item>
                        <ItemContent>
                          <ItemDescription>{t("server.desktop.beforeSignInApproved")}</ItemDescription>
                          <ItemDescription>
                            {t(
                              before().openAtLogin
                                ? "server.desktop.beforeSignInOpenAtLogin"
                                : "server.desktop.beforeSignInNotOpenAtLogin",
                            )}
                          </ItemDescription>
                        </ItemContent>
                      </Item>
                    </Show>
                    <Show when={before().state === "update"}>
                      <Item>
                        <ItemContent>
                          <ItemDescription>{t("server.desktop.beforeSignInUpdateWindows")}</ItemDescription>
                        </ItemContent>
                        <ItemActions>
                          <Button type="button" size="sm" disabled={state.busy} onClick={() => void change(true, true)}>
                            {t("server.desktop.lockedUpdateAction")}
                          </Button>
                        </ItemActions>
                      </Item>
                    </Show>
                  </Show>
                )}
              </Show>
              <Show when={state.busy && status().platform !== "linux"}>
                <Item>
                  <ItemContent>
                    <ItemDescription>{t("server.desktop.lockedWaiting")}</ItemDescription>
                  </ItemContent>
                </Item>
              </Show>
            </Match>
          </Switch>
        )}
      </Show>
    </>
  );
}
