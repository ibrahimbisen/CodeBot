import { LOCAL_PROFILE_USER } from "@codebot/contracts/ipc";
import { AppLoadingScreen } from "@codebot/ui/features/account/AppLoadingScreen";
import { UpdateRequiredScreen } from "@codebot/ui/features/updates/UpdateRequiredScreen";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, Loading, onSettled, Show } from "solid-js";
import { appPort } from "./app-port";
import { useAuth } from "./features/account/account-context";
import { useProviderDetection } from "./features/custom-providers/provider-detection-context";
import { FirstRunSignIn, firstRunSignInWanted } from "./features/onboarding/FirstRunSignIn";
import { useSetup } from "./features/onboarding/onboarding-context";
import { SetupReadError } from "./features/onboarding/SetupReadError";
import { useSetupProviderProps } from "./features/onboarding/setup-provider-props";
import { useServerScope } from "./features/servers/server-scope";
import { useServerSelection } from "./features/servers/server-selection";
import { useServers } from "./features/servers/servers-context";
import { useUpdates } from "./features/updates/updates-context";
import { WhatsNewOverlay } from "./features/updates/WhatsNewOverlay";
import { QuitShortcutHint } from "./features/window/QuitShortcutHint";
import { startsAfterRestart } from "./features/window/restarted-start";
import { assembleWindowOnce } from "./features/window/window-assemble";
import { useI18n } from "./i18n-context";
import { FirstRunFlow, InitialSetup } from "./lazy-views";
import { usePlatform } from "./platform";
import { reportWorkspaceReady } from "./renderer-timing";
import { startupLoadingScene } from "./startup-animation-preference";
import { WorkspaceShell } from "./WorkspaceShell";

let startupSplashPlayed = false;

const STARTUP_LIMIT_MS = 15_000;

export function skipStartupSplash(): void {
  startupSplashPlayed = true;
}

function LoadingScreen() {
  const { t } = useText();
  return <div class="initial-setup-screen" role="status" aria-label={t("app.loading")} />;
}

export function AppAccessGate() {
  const { t } = useText();
  const platform = usePlatform();
  const i18n = useI18n();
  const auth = useAuth();
  const setup = useSetup();
  const scope = useServerScope();
  const setupProviders = useSetupProviderProps();
  const detection = useProviderDetection();
  const { joinRemoteDuringSetup, openServerDuringSetup } = useServerSelection();
  const { servers } = useServers();
  const accountServers = createMemo(() =>
    servers().filter((server) => server.kind === "remote" && server.thisComputer !== true),
  );
  const updates = useUpdates();
  const [requiredUpdateDismissed, setRequiredUpdateDismissed] = createSignal(false);
  const updateRequired = () => updates.status().requiredVersion !== undefined && !requiredUpdateDismissed();
  const languageLoaded = createMemo<boolean>((was) => was === true || i18n.ready());
  const started = () => setup.setupLoaded() && platform.appInfo() !== null && languageLoaded();
  const [splashShown, setSplashShown] = createSignal(!platform.landingPreview && !startsAfterRestart());
  const splashExit = () => {
    if (platform.chatWindow !== null) return undefined;
    return !startupSplashPlayed && setup.setupState()?.completed !== true ? "playToEnd" : "fade";
  };
  const [splashOpen, setSplashOpen] = createSignal(false);
  const splashMoving = () => splashShown() && !splashOpen();
  const [workspaceReady, setWorkspaceReady] = createSignal(false);
  const [startupOverdue, setStartupOverdue] = createSignal(false);
  onSettled(() => {
    const limit = setTimeout(() => setStartupOverdue(true), STARTUP_LIMIT_MS);
    return () => clearTimeout(limit);
  });
  const accountStatus = () => {
    const status = auth.centralAuth().status;
    return status === "loading" && startupOverdue() ? "signed_out" : status;
  };
  const accountResolved = createMemo<boolean>((was) => was === true || accountStatus() !== "loading");
  const shownAccount = () => (accountResolved() ? (auth.signedInAccount() ?? LOCAL_PROFILE_USER) : null);
  const workspaceShown = () =>
    !!shownAccount() && (setup.setupState()?.completed === true || !scope.connection.hasContent);
  const splashReady = () =>
    started() &&
    accountStatus() !== "loading" &&
    (!workspaceShown() || workspaceReady() || updateRequired() || startupOverdue());
  const assembleWindow = () =>
    assembleWindowOnce(
      !startupSplashPlayed &&
        platform.chatWindow === null &&
        workspaceShown() &&
        !updateRequired() &&
        startupLoadingScene() === "pile",
    );
  createEffect(started, (ready) => {
    if (ready) performance.mark("codebot:app-started");
  });
  createEffect(workspaceReady, (ready) => {
    if (ready && platform.chatWindow === null) reportWorkspaceReady();
  });

  return (
    <>
      <Show when={started() && updateRequired()}>
        <UpdateRequiredScreen
          status={updates.status()}
          logoVariant={platform.appInfo()?.variant ?? "production"}
          onUpdate={updates.runAction}
          onOpenDownloadPage={() => void appPort().openExternal("download")}
          onDismiss={() => setRequiredUpdateDismissed(true)}
        />
      </Show>
      <Show when={started() && !updateRequired()}>
        <Show when={shownAccount()} fallback={<LoadingScreen />}>
          {(account) => (
            <Show
              when={setup.setupState()?.completed}
              fallback={
                <Show
                  when={scope.connection.hasContent}
                  fallback={
                    <WorkspaceShell
                      account={account}
                      behindSplash={splashMoving}
                      onStartupReady={() => setWorkspaceReady(true)}
                    />
                  }
                >
                  <Show when={!setup.setupReadFailed()} fallback={<SetupReadError />}>
                    <Show
                      when={setup.pendingInviteUrl().trim()}
                      fallback={
                        <Show
                          when={platform.landingPreview || !firstRunSignInWanted(accountStatus())}
                          fallback={<FirstRunSignIn />}
                        >
                          <Loading fallback={<LoadingScreen />}>
                            <FirstRunFlow
                              {...setupProviders}
                              state={
                                setup.setupState() ?? {
                                  completed: false,
                                  preferredProvider: null,
                                  preferredModel: null,
                                }
                              }
                              platform={platform.appInfo()?.platform ?? "darwin"}
                              onSave={setup.saveSetup}
                              onProviderStepShown={detection.scanOnce}
                              logoVariant={platform.appInfo()?.variant ?? "production"}
                              existingServers={accountServers()}
                              onOpenServer={openServerDuringSetup}
                            />
                          </Loading>
                        </Show>
                      }
                    >
                      <Loading fallback={<LoadingScreen />}>
                        <InitialSetup
                          {...setupProviders}
                          state={
                            setup.setupState() ?? { completed: false, preferredProvider: null, preferredModel: null }
                          }
                          platform={platform.appInfo()?.platform ?? "darwin"}
                          accountEmail={account().email}
                          inviteUrl={setup.pendingInviteUrl()}
                          onSave={setup.saveSetup}
                          onPreviewInvite={setup.previewInvite}
                          onJoinRemote={joinRemoteDuringSetup}
                          onLogout={auth.logoutCentralAccount}
                        />
                      </Loading>
                    </Show>
                  </Show>
                </Show>
              }
            >
              <WorkspaceShell
                account={account}
                behindSplash={splashMoving}
                onStartupReady={() => setWorkspaceReady(true)}
              />
            </Show>
          )}
        </Show>
      </Show>
      <WhatsNewOverlay
        ready={
          !platform.chatWindow &&
          !updateRequired() &&
          !splashShown() &&
          !!shownAccount() &&
          (setup.setupState()?.completed === true || !scope.connection.hasContent)
        }
      />
      <QuitShortcutHint />
      <Show when={splashShown()}>
        <AppLoadingScreen
          label={t("app.loading")}
          title={t("app.loading")}
          scene={startupLoadingScene()}
          ready={splashReady()}
          exit={splashExit()}
          onMountViews={() => setSplashOpen(true)}
          onExitStart={assembleWindow}
          onExited={() => {
            assembleWindow();
            startupSplashPlayed = true;
            setSplashShown(false);
          }}
        />
      </Show>
    </>
  );
}
