import type { PeopleAccess, PersonAccess, PersonAccessEntry } from "@codebot/contracts/chat-invitations";
import { createEffect, createMemo, createSignal } from "solid-js";
import { invitationsPort } from "../invitations/invitations-port";

export type PeopleAccessStatus = "hidden" | "loading" | "ready" | "failed";

export interface PeopleAccessStore {
  people: () => readonly PersonAccessEntry[];
  /** `hidden`: the account is not the owner of the service, or the service is old. The window shows nothing. */
  status: () => PeopleAccessStatus;
  saving: () => string | null;
  saveFailed: () => boolean;
  waiting: () => number;
  set: (userId: string, access: PersonAccess) => Promise<void>;
  reload: () => void;
}

export function createPeopleAccessStore(open: () => boolean): PeopleAccessStore {
  const [people, setPeople] = createSignal<readonly PersonAccessEntry[]>([]);
  const [status, setStatus] = createSignal<PeopleAccessStatus>("hidden");
  const [saving, setSaving] = createSignal<string | null>(null);
  const [saveFailed, setSaveFailed] = createSignal(false);
  const [revision, setRevision] = createSignal(0);
  const wanted = createMemo(() => open());
  createEffect(
    () => ({ open: wanted(), revision: revision() }),
    ({ open }) => {
      if (!open) return;
      const port = window.codebot?.chatInvitations;
      if (!port?.access) return;
      let current = true;
      if (status() === "hidden") setStatus("loading");
      void port
        .access()
        .then((answer: PeopleAccess) => {
          if (!current) return;
          setPeople(answer.people);
          setStatus(answer.supported ? "ready" : "hidden");
        })
        .catch(() => {
          if (current) setStatus((before) => (before === "ready" ? before : "failed"));
        });
      return () => {
        current = false;
      };
    },
  );
  return {
    people,
    status,
    saving,
    saveFailed,
    waiting: () => people().filter((person) => person.access === "waiting").length,
    reload: () => setRevision((value) => value + 1),
    async set(userId, access) {
      setSaving(userId);
      setSaveFailed(false);
      try {
        await invitationsPort().setAccess({ userId, access });
        setPeople((list) => list.map((person) => (person.userId === userId ? { ...person, access } : person)));
      } catch {
        setSaveFailed(true);
      }
      setSaving(null);
    },
  };
}
