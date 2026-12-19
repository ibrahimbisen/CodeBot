import { EMPTY_PEOPLE_DIRECTORY, type PeopleDirectory } from "@codebot/contracts/chat-invitations";
import { createEffect, createMemo, createSignal, untrack } from "solid-js";
import { useAuth } from "../account/account-context";

export type DirectoryStatus = "idle" | "loading" | "ready" | "failed";

const held = new Map<string, PeopleDirectory>();

export function rememberedDirectory(accountKey: string): PeopleDirectory | undefined {
  return held.get(accountKey);
}

export function forgetDirectories(): void {
  held.clear();
}

export function usePeopleDirectory(wanted: () => boolean): {
  directory: () => PeopleDirectory;
  status: () => DirectoryStatus;
  refresh: () => void;
} {
  const { centralAuth } = useAuth();
  const open = createMemo(() => wanted());
  const accountKey = createMemo(() => {
    const auth = centralAuth();
    return auth.status === "signed_in" ? auth.user.id : "";
  });
  const [directory, setDirectory] = createSignal<PeopleDirectory>(EMPTY_PEOPLE_DIRECTORY);
  const [status, setStatus] = createSignal<DirectoryStatus>("idle");
  const [revision, setRevision] = createSignal(0);
  createEffect(
    () => ({ open: open(), account: accountKey(), revision: revision() }),
    ({ open, account }) => {
      if (!open) return;
      const api = window.codebot?.chatInvitations;
      const remembered = held.get(account);
      setDirectory(remembered ?? EMPTY_PEOPLE_DIRECTORY);
      if (!api || !account) {
        setStatus("failed");
        return;
      }
      setStatus(remembered ? "ready" : "loading");
      let current = true;
      void api
        .directory()
        .then((answer) => {
          if (!current) return;
          held.set(account, answer);
          setDirectory(answer);
          setStatus("ready");
        })
        .catch(() => {
          if (current) setStatus("failed");
        });
      const stop = api.onChanged(() => {
        if (current) untrack(() => setRevision((value) => value + 1));
      });
      return () => {
        current = false;
        stop();
      };
    },
  );
  return { directory, status, refresh: () => setRevision((value) => value + 1) };
}
