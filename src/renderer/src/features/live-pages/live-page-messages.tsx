import { AppWindow, Button, TriangleAlert } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import type { LivePagesController } from "./live-pages-controller";

export function LivePagesMessage(props: {
  title: string;
  description?: string | undefined;
  tone?: "danger" | undefined;
  children?: JSX.Element;
}): JSX.Element {
  return (
    <div class="file-list-message" role={props.tone === "danger" ? "alert" : "status"}>
      <Show when={props.tone === "danger"} fallback={<AppWindow class="live-pages-message-icon" aria-hidden="true" />}>
        <TriangleAlert class="file-list-message-icon" aria-hidden="true" />
      </Show>
      <p class="file-list-message-title">{props.title}</p>
      <Show when={props.description}>
        <p class="file-list-message-description">{props.description}</p>
      </Show>
      {props.children}
    </div>
  );
}

export function LivePagesSignInMessage(props: {
  account: LivePagesController["state"]["account"];
  onSignIn: (button: HTMLElement) => void;
}): JSX.Element {
  const { t } = useText();
  const description = () => {
    if (props.account === "expired") return t("cloudSync.account.expired");
    return props.account === "pending" ? t("cloudSync.account.waiting") : t("livePages.signedOutDetail");
  };
  return (
    <LivePagesMessage
      title={props.account === "expired" ? t("livePages.expired") : t("livePages.signedOut")}
      description={description()}
    >
      <Button size="sm" onClick={(event) => props.onSignIn(event.currentTarget)}>
        {t("livePages.openSettings")}
      </Button>
    </LivePagesMessage>
  );
}
