import { Button, UsersRound } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { Match, Switch } from "solid-js";
import type { ContactsAccess } from "./local-people";

export function ContactsPrompt(props: { access: ContactsAccess; onAsk: () => void }) {
  const { t } = useText();
  return (
    <Switch>
      <Match when={props.access === "unknown"}>
        <div class="person-contacts-prompt">
          <Button type="button" size="sm" variant="secondary" onClick={props.onAsk}>
            <UsersRound aria-hidden="true" />
            {t("people.contacts.suggest")}
          </Button>
          <span class="person-suggestion-note">{t("people.contacts.note")}</span>
        </div>
      </Match>
      <Match when={props.access === "denied"}>
        <p class="person-suggestion-note person-contacts-denied" role="status">
          {t("people.contacts.denied")}
        </p>
      </Match>
    </Switch>
  );
}
