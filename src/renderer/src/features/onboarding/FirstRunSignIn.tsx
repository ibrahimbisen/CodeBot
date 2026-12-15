import { Button } from "@codebot/ui";
import { AccountServiceCard } from "@codebot/ui/features/settings/AccountServiceCard";
import { useText } from "@codebot/ui/text";
import { createSignal } from "solid-js";
import { useAuth } from "../account/account-context";

const SKIPPED_STORAGE_KEY = "codebot:first-run-sign-in-skipped";

function readSkipped(): boolean {
  try {
    return window.localStorage.getItem(SKIPPED_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

const [skipped, setSkipped] = createSignal(typeof window === "undefined" ? false : readSkipped());

/** True when the first start must ask for an account: not signed in, and the user did not skip it on this computer. */
export function firstRunSignInWanted(status: string): boolean {
  return status !== "signed_in" && status !== "loading" && !skipped();
}

function skip(): void {
  try {
    window.localStorage.setItem(SKIPPED_STORAGE_KEY, "1");
  } catch {
    // The choice then lasts until the app closes.
  }
  setSkipped(true);
}

/** The first step at the first start: sign in or create an account, or continue without one (a local profile). */
export function FirstRunSignIn() {
  const { t } = useText();
  const auth = useAuth();
  return (
    <main class="onboarding-screen first-run-screen" data-step="sign-in">
      <div class="onboarding-shell">
        <section class="onboarding-panel first-run-sign-in" aria-labelledby="onboarding-title">
          <h1 id="onboarding-title" class="first-run-choice-title">
            {t("onboarding.signIn.title")}
          </h1>
          <p class="onboarding-description">{t("onboarding.signIn.description")}</p>
          <div class="first-run-sign-in-card">
            <AccountServiceCard
              model={{
                state: auth.centralAuth(),
                settings: auth.serviceSettings(),
                onSaveUrl: async (url: string | null) => {
                  await auth.setServiceUrl(url);
                },
                onCheckUrl: auth.checkServiceUrl,
                onSignIn: auth.signIn,
                onCancelSignIn: auth.cancelSignIn,
                onPasswordSignIn: auth.passwordSignIn,
              }}
            />
          </div>
          <Button type="button" variant="ghost" class="first-run-sign-in-skip" onClick={skip}>
            {t("onboarding.signIn.skip")}
          </Button>
          <p class="first-run-sign-in-skip-detail">{t("onboarding.signIn.skipDetail")}</p>
        </section>
      </div>
    </main>
  );
}
