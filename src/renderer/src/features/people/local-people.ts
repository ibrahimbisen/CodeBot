import { normalizeEmailAddress } from "@codebot/contracts/validation";
import { createEffect, createSignal } from "solid-js";
import type { KnownPerson } from "./known-people";

export type ContactsAccess = "unavailable" | "unknown" | "allowed" | "denied";

export interface LocalContact {
  name: string | null;
  email: string;
  photo: string | null;
}

export interface ShareRequest {
  kind: "messages" | "mail";
  to?: string | null;
  subject: string;
  body: string;
}

export interface LocalPeopleApi {
  contactsAccess: () => Promise<"unknown" | "allowed" | "denied">;
  askContacts: () => Promise<"unknown" | "allowed" | "denied">;
  findContacts: (query: string) => Promise<LocalContact[]>;
  shareLink: (request: ShareRequest) => Promise<void>;
}

declare global {
  interface Window {
    codebotLocalPeople?: LocalPeopleApi;
  }
}

const SEARCH_DELAY_MS = 120;

export function canShareLink(): boolean {
  return window.codebotLocalPeople !== undefined;
}

export function shareLink(request: ShareRequest): Promise<void> {
  const api = window.codebotLocalPeople;
  return api ? api.shareLink(request) : Promise.reject(new Error("Sharing is not available."));
}

export function useContacts(query: () => string): {
  access: () => ContactsAccess;
  matches: () => KnownPerson[];
  ask: () => Promise<void>;
} {
  const api = window.codebotLocalPeople;
  const [access, setAccess] = createSignal<ContactsAccess>(api ? "unknown" : "unavailable");
  const [matches, setMatches] = createSignal<KnownPerson[]>([]);
  if (api) {
    void api
      .contactsAccess()
      .then(setAccess)
      .catch(() => setAccess("denied"));
  }
  createEffect(
    () => ({ typed: query().trim(), granted: access() === "allowed" }),
    ({ typed, granted }) => {
      if (!api) return;
      let current = true;
      const timer = setTimeout(
        () => {
          if (!granted || !typed) {
            setMatches([]);
            return;
          }
          void api
            .findContacts(typed)
            .then((found) => {
              if (!current) return;
              setMatches(
                found.flatMap((contact) => {
                  const email = normalizeEmailAddress(contact.email);
                  return email ? [{ email, name: contact.name, avatarUrl: contact.photo }] : [];
                }),
              );
            })
            .catch(() => {
              if (current) setMatches([]);
            });
        },
        granted && typed ? SEARCH_DELAY_MS : 0,
      );
      return () => {
        current = false;
        clearTimeout(timer);
      };
    },
  );
  return {
    access,
    matches,
    ask: async () => {
      if (!api) return;
      try {
        const answer = await api.askContacts();
        setAccess(answer === "unknown" ? "denied" : answer);
      } catch {
        setAccess("denied");
      }
    },
  };
}
