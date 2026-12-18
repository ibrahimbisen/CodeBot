import { Button, Mail, MessageSquare } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createStore, Show } from "solid-js";
import { canShareLink, shareLink } from "./local-people";

interface ShareLinkInput {
  link: () => string;
  chatName: () => string;
  email: () => string | null | undefined;
}

export function createShareLink(input: ShareLinkInput) {
  const { t } = useText();
  const [state, setState] = createStore<{ open: boolean; error: boolean }>({ open: false, error: false });
  async function share(kind: "messages" | "mail"): Promise<void> {
    setState((draft) => {
      draft.error = false;
    });
    try {
      await shareLink({
        kind,
        to: input.email() ?? null,
        subject: t("people.share.subject"),
        body: t("people.share.text", { name: input.chatName(), link: input.link() }),
      });
    } catch {
      setState((draft) => {
        draft.error = true;
      });
    }
  }
  return {
    open: () => state.open,
    error: () => state.error,
    toggle: () =>
      setState((draft) => {
        draft.open = !draft.open;
      }),
    share,
  };
}

type ShareLink = ReturnType<typeof createShareLink>;

export function ShareLinkToggle(props: { share: ShareLink }) {
  const { t } = useText();
  return (
    <Show when={canShareLink()}>
      <Button
        type="button"
        size="sm"
        variant="secondary"
        aria-expanded={props.share.open() ? "true" : "false"}
        onClick={props.share.toggle}
      >
        {t("people.share.action")}
      </Button>
    </Show>
  );
}

export function ShareLinkChoices(props: { share: ShareLink }) {
  const { t } = useText();
  return (
    <Show when={canShareLink() && props.share.open()}>
      <div class="share-link-choices">
        <Button type="button" size="sm" variant="secondary" onClick={() => void props.share.share("messages")}>
          <MessageSquare aria-hidden="true" />
          {t("people.share.messages")}
        </Button>
        <Button type="button" size="sm" variant="secondary" onClick={() => void props.share.share("mail")}>
          <Mail aria-hidden="true" />
          {t("people.share.mail")}
        </Button>
        <Show when={props.share.error()}>
          <span class="person-suggestion-note" role="alert">
            {t("people.share.failed")}
          </span>
        </Show>
      </div>
    </Show>
  );
}
