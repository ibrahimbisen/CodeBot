import type { AccountServiceCheck, AccountServiceSettings, CentralAuthState } from "@codebot/contracts/ipc";
import {
  Badge,
  Button,
  Input,
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemTitle,
  SettingsSection,
  Text,
} from "@codebot/ui";
import { createEffect, createSignal, Match, Show, Switch } from "solid-js";
import { useText } from "../../text";

export interface AccountServiceModel {
  state: CentralAuthState;
  settings: AccountServiceSettings | null;
  onSaveUrl: (url: string | null) => Promise<void>;
  onCheckUrl: (address: string) => Promise<AccountServiceCheck>;
  onSignIn: () => Promise<void>;
  onCancelSignIn: () => Promise<void>;
  onSignOut?: (() => Promise<void>) | undefined;
}

interface AccountServiceCardProps {
  model: AccountServiceModel;
}

type ServerCheck =
  | { phase: "idle" }
  | { phase: "checking"; address: string }
  | { phase: "found"; address: string; result: AccountServiceCheck }
  | { phase: "failed"; address: string; message: string };

type FailureKey = "account.service.saveFailed" | "account.service.signInFailed" | "account.menu.signOutFailed";

const SECURE_PREFIX = "https://";

function addressOf(url: string | null): string {
  if (url === null) return "";
  return url.startsWith(SECURE_PREFIX) ? url.slice(SECURE_PREFIX.length) : url;
}

export function AccountServiceCard(props: AccountServiceCardProps) {
  const { t, errorMessage } = useText();
  const [address, setAddress] = createSignal("");
  const [check, setCheck] = createSignal<ServerCheck>({ phase: "idle" });
  const [busy, setBusy] = createSignal(false);
  const [problem, setProblem] = createSignal<string | null>(null);
  let addressInput: HTMLInputElement | undefined;
  let checkGeneration = 0;

  const savedUrl = () => props.model.settings?.url ?? null;
  const fixed = () => props.model.settings?.fixedByEnvironment === true;
  const signedIn = () => props.model.state.status === "signed_in";
  const waiting = () => props.model.state.status === "browser_sign_in" && props.model.state.issue === undefined;
  const typed = () => address().trim();
  const issue = () => {
    const state = props.model.state;
    return state.status === "browser_sign_in" || state.status === "error" ? state.issue : undefined;
  };
  const currentCheck = (): ServerCheck => {
    const value = check();
    return value.phase === "idle" || value.address === typed() ? value : { phase: "idle" };
  };
  const checking = () => currentCheck().phase === "checking";
  const found = () => {
    const value = currentCheck();
    return value.phase === "found" ? value.result : null;
  };
  const failure = () => {
    const value = currentCheck();
    return value.phase === "failed" ? value.message : null;
  };
  const signedInUser = () => {
    const state = props.model.state;
    if (state.status !== "signed_in") return "";
    return state.user.name?.trim() || state.user.email;
  };
  const connectBlockedReason = () => (typed() === "" ? t("account.service.connectNeedsAddress") : null);

  createEffect(
    () => savedUrl(),
    (url) => {
      setAddress(addressOf(url));
    },
  );

  createEffect(
    () => (signedIn() ? null : savedUrl()),
    (url) => {
      if (url !== null && check().phase === "idle") void verify(addressOf(url));
    },
  );

  async function verify(input: string): Promise<AccountServiceCheck | null> {
    const generation = ++checkGeneration;
    setCheck({ phase: "checking", address: input });
    try {
      const result = await props.model.onCheckUrl(input);
      if (generation !== checkGeneration) return null;
      setCheck({ phase: "found", address: input, result });
      return result;
    } catch (cause) {
      if (generation === checkGeneration) {
        setCheck({ phase: "failed", address: input, message: errorMessage(cause, t("account.service.checkFailed")) });
      }
      return null;
    }
  }

  async function attempt(action: () => Promise<void>, fallbackKey: FailureKey): Promise<boolean> {
    try {
      await action();
      return true;
    } catch (cause) {
      setProblem(errorMessage(cause, t(fallbackKey)));
      return false;
    }
  }

  async function connect() {
    const input = typed();
    if (busy() || input === "") return;
    setBusy(true);
    setProblem(null);
    const result = found() ?? (await verify(input));
    if (result !== null) {
      const saved =
        fixed() || result.url === savedUrl()
          ? true
          : await attempt(() => props.model.onSaveUrl(result.url), "account.service.saveFailed");
      if (saved) await attempt(props.model.onSignIn, "account.service.signInFailed");
    }
    setBusy(false);
  }

  async function signOut(onSignOut: () => Promise<void>, changeServer: boolean) {
    if (busy()) return;
    setBusy(true);
    setProblem(null);
    const done = await attempt(onSignOut, "account.menu.signOutFailed");
    setBusy(false);
    if (!done || !changeServer) return;
    checkGeneration += 1;
    setCheck({ phase: "idle" });
    setAddress("");
    queueMicrotask(() => addressInput?.focus());
  }

  const connectLabel = () => {
    if (checking()) return t("account.service.checking");
    const result = found();
    if (result === null) return t("account.service.connect");
    return result.providerName === null
      ? t("account.service.signIn.action")
      : t("account.service.signIn.provider", { provider: result.providerName });
  };

  const errorText = (message: string) => (
    <Text role="alert" class="settings-modal-error">
      {message}
    </Text>
  );

  return (
    <SettingsSection title={t("account.service.title")} description={t("account.service.description")}>
      <ItemGroup class="settings-modal-card">
        <Show
          when={!signedIn()}
          fallback={
            <Item data-settings-row="account.service.connected.title">
              <ItemContent>
                <ItemTitle>
                  <span class="account-service-status">
                    <Badge variant="success-light">{t("account.service.connected.badge")}</Badge>
                    {t("account.service.connected.title", { host: addressOf(savedUrl()) })}
                  </span>
                </ItemTitle>
                <ItemDescription>
                  {t("account.service.connected.description", { user: signedInUser() })}
                </ItemDescription>
                <Show when={problem()}>{(message) => errorText(message())}</Show>
              </ItemContent>
              <Show when={props.model.onSignOut}>
                {(onSignOut) => (
                  <ItemActions>
                    <Show when={!fixed()}>
                      <Button
                        variant="outline"
                        size="sm"
                        disabled={busy()}
                        onClick={() => void signOut(onSignOut(), true)}
                      >
                        {t("account.service.changeServer")}
                      </Button>
                    </Show>
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={busy()}
                      onClick={() => void signOut(onSignOut(), false)}
                    >
                      {t("account.menu.signOut")}
                    </Button>
                  </ItemActions>
                )}
              </Show>
            </Item>
          }
        >
          <Item data-settings-row="account.service.address.title">
            <ItemContent>
              <ItemTitle>{t("account.service.address.title")}</ItemTitle>
              <Input
                ref={(element) => {
                  addressInput = element;
                }}
                class="account-service-address"
                type="text"
                inputmode="url"
                size="sm"
                autocomplete="off"
                autocapitalize="off"
                spellcheck={false}
                aria-label={t("account.service.address.title")}
                placeholder={t("account.service.address.placeholder")}
                value={address()}
                disabled={fixed() || waiting()}
                onInput={(event) => {
                  setAddress(event.currentTarget.value);
                  setProblem(null);
                }}
                onKeyDown={(event) => {
                  if (event.key === "Enter") void connect();
                }}
              />
              <Switch
                fallback={
                  <ItemDescription>
                    {fixed()
                      ? t("account.service.address.fixed")
                      : (connectBlockedReason() ?? t("account.service.address.description"))}
                  </ItemDescription>
                }
              >
                <Match when={waiting()}>
                  <ItemDescription>{t("account.service.signIn.waiting")}</ItemDescription>
                </Match>
                <Match when={checking()}>
                  <ItemDescription aria-live="polite">{t("account.service.checkingStatus")}</ItemDescription>
                </Match>
                <Match when={found()}>
                  {(result) => (
                    <ItemDescription aria-live="polite">
                      <span class="account-service-status">
                        <Badge variant="success-light">{t("account.service.found")}</Badge>
                        {result().providerName === null
                          ? t("account.service.foundNext")
                          : t("account.service.foundProvider", { provider: result().providerName ?? "" })}
                      </span>
                    </ItemDescription>
                  )}
                </Match>
                <Match when={failure()}>{(message) => errorText(message())}</Match>
              </Switch>
              <Show when={issue()}>{(shown) => errorText(shown().message)}</Show>
              <Show when={problem()}>{(message) => errorText(message())}</Show>
            </ItemContent>
            <ItemActions>
              <Show
                when={waiting()}
                fallback={
                  <Button
                    size="sm"
                    disabled={busy() || checking() || connectBlockedReason() !== null}
                    title={connectBlockedReason() ?? undefined}
                    onClick={() => void connect()}
                  >
                    {connectLabel()}
                  </Button>
                }
              >
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => void attempt(props.model.onCancelSignIn, "account.service.signInFailed")}
                >
                  {t("account.service.signIn.cancel")}
                </Button>
              </Show>
            </ItemActions>
          </Item>
        </Show>
      </ItemGroup>
    </SettingsSection>
  );
}
