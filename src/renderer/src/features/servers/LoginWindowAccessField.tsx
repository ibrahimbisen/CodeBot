import type { LoginWindowAccessStatus, SetLoginWindowAccessInput } from "@codebot/contracts/ipc";
import { Button, Item, ItemActions, ItemContent, ItemDescription, ItemTitle, SwitchField } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createStore, onSettled, Show } from "solid-js";
import { serversPort } from "./servers-port";

const FAILURES = {
  load: "server.desktop.beforeSignInLoadFailed",
  change: "server.desktop.beforeSignInSaveFailed",
} as const;

type Work = keyof typeof FAILURES;

interface LoginWindowAccessState {
  status: LoginWindowAccessStatus | null;
  busy: Work | null;
  error: string | null;
}

export function LoginWindowAccessField() {
  const { t, errorMessage } = useText();
  const [state, setState] = createStore<LoginWindowAccessState>({ status: null, busy: null, error: null });

  async function run(kind: Work, work: () => Promise<LoginWindowAccessStatus>): Promise<void> {
    setState((draft) => {
      draft.busy = kind;
      draft.error = null;
    });
    try {
      const status = await work();
      setState((draft) => {
        draft.status = status;
      });
    } catch (error) {
      setState((draft) => {
        draft.error = errorMessage(error, t(FAILURES[kind]));
      });
    } finally {
      setState((draft) => {
        draft.busy = null;
      });
    }
  }

  const load = () => run("load", () => serversPort().host.getLoginWindowAccess());
  const change = (action: SetLoginWindowAccessInput["action"]) =>
    run("change", () => serversPort().host.setLoginWindowAccess({ action }));

  onSettled(() => {
    void load();
  });

  const allowedText = (allowed: boolean | null) =>
    t(
      allowed === null
        ? "server.desktop.beforeSignInUnknown"
        : allowed
          ? "server.desktop.beforeSignInAllowed"
          : "server.desktop.beforeSignInNotAllowed",
    );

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
      <Show when={state.status?.state === "unsupported" ? null : state.status}>
        {(status) => (
          <>
            <SwitchField
              checked={status().state !== "off"}
              disabled={state.busy !== null}
              onChange={(enabled) => void change(enabled ? "on" : "off")}
              label={t("server.desktop.beforeSignInLabel")}
              description={t("server.desktop.beforeSignInDescriptionMac")}
            />
            <Show when={status().fileVault}>
              <Item>
                <ItemContent>
                  <ItemDescription>{t("server.desktop.beforeSignInFileVault")}</ItemDescription>
                </ItemContent>
              </Item>
            </Show>
            <Show when={status().state === "update"}>
              <Item>
                <ItemContent>
                  <ItemDescription>{t("server.desktop.beforeSignInUpdate")}</ItemDescription>
                </ItemContent>
                <ItemActions>
                  <Button type="button" size="sm" disabled={state.busy !== null} onClick={() => void change("on")}>
                    {t("server.desktop.lockedUpdateAction")}
                  </Button>
                </ItemActions>
              </Item>
            </Show>
            <Show when={status().state !== "off"}>
              <Item>
                <ItemContent>
                  <ItemTitle>{t("server.desktop.beforeSignInScreenRecording")}</ItemTitle>
                  <ItemDescription>{allowedText(status().screenRecording)}</ItemDescription>
                </ItemContent>
              </Item>
              <Item>
                <ItemContent>
                  <ItemTitle>{t("server.desktop.beforeSignInAccessibility")}</ItemTitle>
                  <ItemDescription>{allowedText(status().accessibility)}</ItemDescription>
                </ItemContent>
              </Item>
              <Show when={!status().screenRecording || !status().accessibility}>
                <Item>
                  <ItemContent>
                    <ItemDescription>{t("server.desktop.beforeSignInPermissionHelp")}</ItemDescription>
                  </ItemContent>
                  <ItemActions>
                    <Button
                      type="button"
                      size="sm"
                      disabled={state.busy !== null}
                      onClick={() => void change("permissions")}
                    >
                      {t("server.desktop.beforeSignInAsk")}
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={state.busy !== null}
                      onClick={() => void load()}
                    >
                      {t("server.desktop.beforeSignInCheck")}
                    </Button>
                  </ItemActions>
                </Item>
              </Show>
            </Show>
            <Show when={state.busy === "change"}>
              <Item>
                <ItemContent>
                  <ItemDescription>{t("server.desktop.lockedWaiting")}</ItemDescription>
                </ItemContent>
              </Item>
            </Show>
          </>
        )}
      </Show>
    </>
  );
}
