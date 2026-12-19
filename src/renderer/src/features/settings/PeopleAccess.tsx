import { PeopleAccessSection } from "@codebot/ui/features/settings/PeopleAccessSection";
import { Show } from "solid-js";
import type { PeopleAccessStore } from "./people-access-store";

export function PeopleAccess(props: { store: PeopleAccessStore }) {
  return (
    <Show when={props.store.status() !== "hidden"}>
      <PeopleAccessSection
        model={{
          get people() {
            return props.store.people();
          },
          get loading() {
            return props.store.status() === "loading";
          },
          get failed() {
            return props.store.status() === "failed";
          },
          get saveFailed() {
            return props.store.saveFailed();
          },
          get saving() {
            return props.store.saving();
          },
          onSet: (userId, access) => void props.store.set(userId, access),
          onRetry: () => props.store.reload(),
        }}
      />
    </Show>
  );
}
