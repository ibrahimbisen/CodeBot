import type { SidebarInvitation } from "@codebot/ui/features/sidebar/SidebarInvitationCard";
import type { SidebarProps } from "@codebot/ui/features/sidebar/sidebar-types";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, onSettled } from "solid-js";
import { usePlatform } from "../../platform";
import { useAuth } from "../account/account-context";
import { rememberGuestHostName } from "../channels/guest-chat-state";
import { useGuestChats } from "../channels/guest-chats-context";
import { useServerSelection } from "../servers/server-selection";
import { invitationsPort } from "./invitations-port";
import { createInvitationsStore, errorHasCode, type InvitationsSnapshot } from "./invitations-store";

export const INVITATION_CARDS_SHOWN = 2;

type InvitationProps = Pick<
  SidebarProps,
  | "invitations"
  | "onAcceptInvitation"
  | "onDeclineInvitation"
  | "invitationMore"
  | "invitationNotice"
  | "onBlockInvitationSender"
  | "onDismissInvitationNotice"
>;

export function toSidebarInvitations(
  snapshot: InvitationsSnapshot,
  fallbackName: string,
  shown: number,
): SidebarInvitation[] {
  return snapshot.invitations.slice(0, shown).map((item) => ({
    ...(item.kind === "server" ? { kind: "server" as const, role: item.role ?? "member" } : {}),
    inviteId: item.inviteId,
    chatName: item.chatName,
    hostName: item.from.name?.trim() || fallbackName,
    hostAvatarUrl: item.from.avatarUrl,
    pending: snapshot.pending[item.inviteId] ?? null,
    error: snapshot.errors[item.inviteId] ?? null,
  }));
}

export function useSidebarInvitations(compact: () => boolean): () => InvitationProps {
  const { t, errorMessage } = useText();
  const platform = usePlatform();
  const guestChats = useGuestChats();
  const { centralAuth } = useAuth();
  const { selectServer } = useServerSelection();
  const mainWindow = !platform.chatWindow;
  const store = createInvitationsStore({
    port: mainWindow ? invitationsPort() : emptyPort,
    openChat: (serverId, hostName) => {
      if (hostName !== null) rememberGuestHostName(serverId, hostName);
      guestChats.openInvitedChat(serverId);
    },
    openServer: (serverId) => void selectServer(serverId, false),
    errorText: (error, kind, name) =>
      errorHasCode(error, "rate_limited")
        ? t("chat-invitations.card.rateLimited")
        : errorMessage(
            error,
            kind === "accept"
              ? t("chat-invitations.card.acceptFailed")
              : kind === "decline"
                ? t("chat-invitations.card.declineFailed")
                : t("chat-invitations.card.blockFailed", {
                    name: name?.trim() || t("chat-invitations.card.fallbackName"),
                  }),
          ),
  });
  const [snapshot, setSnapshot] = createSignal(store.snapshot());
  const [expanded, setExpanded] = createSignal(false);
  const [active, setActive] = createSignal(typeof document !== "undefined" && document.hasFocus() && !document.hidden);
  const account = () => {
    const auth = centralAuth();
    return auth.status === "signed_in" ? auth.user.id : null;
  };

  onSettled(() => {
    if (!mainWindow) return undefined;
    const stopStore = store.subscribe(() => setSnapshot(store.snapshot()));
    const stopEvents = invitationsPort().onChanged(() => void store.refresh());
    const update = () => setActive(document.hasFocus() && !document.hidden);
    window.addEventListener("focus", update);
    window.addEventListener("blur", update);
    document.addEventListener("visibilitychange", update);
    return () => {
      stopStore();
      stopEvents();
      window.removeEventListener("focus", update);
      window.removeEventListener("blur", update);
      document.removeEventListener("visibilitychange", update);
      store.reset();
    };
  });

  createEffect(account, (id) => {
    if (!mainWindow) return;
    store.reset();
    setExpanded(false);
    if (id !== null) void store.refresh();
  });

  const shownCount = () => (expanded() ? Number.POSITIVE_INFINITY : INVITATION_CARDS_SHOWN);
  const fallbackName = () => t("chat-invitations.card.fallbackName");
  const cards = createMemo(() => toSidebarInvitations(snapshot(), fallbackName(), shownCount()));

  createEffect(
    () => ({ ids: compact() || !active() ? [] : cards().map((card) => card.inviteId) }),
    ({ ids }) => store.setVisible(ids),
  );

  return () => {
    const current = snapshot();
    const extra = current.invitations.length - INVITATION_CARDS_SHOWN;
    const notice = current.notice;
    return {
      invitations: cards(),
      onAcceptInvitation: (inviteId) => void store.accept(inviteId),
      onDeclineInvitation: (inviteId) => void store.decline(inviteId),
      invitationMore:
        extra > 0
          ? { count: extra, expanded: expanded(), onToggle: () => setExpanded(!expanded()) }
          : expanded()
            ? { count: 0, expanded: true, onToggle: () => setExpanded(false) }
            : undefined,
      invitationNotice: notice
        ? {
            kind: notice.kind,
            name: notice.name?.trim() || fallbackName(),
            pending: notice.pending,
            error: notice.error,
          }
        : undefined,
      onBlockInvitationSender: () => void store.block(),
      onDismissInvitationNotice: () => store.dismissNotice(),
    };
  };
}

const emptyPort = {
  list: async () => ({ supported: false, invitations: [] }),
  seen: async () => undefined,
  accept: async () => {
    throw new Error("unavailable");
  },
  decline: async () => undefined,
};
