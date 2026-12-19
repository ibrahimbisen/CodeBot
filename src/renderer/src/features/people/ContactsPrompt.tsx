import { Button, UsersRound } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { Match, Switch } from "solid-js";
import type { ContactsAccess } from "./local-people";

export function ContactsPrompt(props: { access: ContactsAccess; onAsk: () => void }) {
  const { t } = useText();
  return (
    <Switch>
      <Match when={props.access === "unknown"}>
        <Button
          type="button"
          size="sm"
          variant="ghost"
          class="person-contacts-row"
          title={t("people.contacts.note")}
          onClick={props.onAsk}
        >
          <UsersRound aria-hidden="true" />
          {t("people.contacts.suggest")}
        </Button>
      </Match>
      <Match when={props.access === "denied"}>
        <p class="person-suggestion-note person-contacts-denied" role="status">
          {t("people.contacts.denied")}
        </p>
      </Match>
    </Switch>
  );
}
