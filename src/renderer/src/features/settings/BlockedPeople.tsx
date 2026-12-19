import { BlockedPeopleSection, type BlockedPerson } from "@codebot/ui/features/settings/BlockedPeopleSection";
import { createSignal, onSettled } from "solid-js";
import { invitationsPort } from "../invitations/invitations-port";

export function BlockedPeople() {
  const [people, setPeople] = createSignal<readonly BlockedPerson[]>([]);
  const [loading, setLoading] = createSignal(true);
  const [failed, setFailed] = createSignal(false);
  const [unblocking, setUnblocking] = createSignal<string | null>(null);

  async function load() {
    setLoading(true);
    setFailed(false);
    try {
      setPeople((await invitationsPort().blocks()).people);
    } catch {
      setFailed(true);
    }
    setLoading(false);
  }

  async function unblock(userId: string) {
    setUnblocking(userId);
    try {
      await invitationsPort().unblock({ userId });
      setPeople(people().filter((person) => person.userId !== userId));
    } catch {
      setFailed(true);
    }
    setUnblocking(null);
  }

  onSettled(() => {
    void load();
  });

  return (
    <BlockedPeopleSection
      model={{
        get people() {
          return people();
        },
        get loading() {
          return loading();
        },
        get failed() {
          return failed();
        },
        get unblocking() {
          return unblocking();
        },
        onUnblock: (userId) => void unblock(userId),
        onRetry: () => void load(),
      }}
    />
  );
}
