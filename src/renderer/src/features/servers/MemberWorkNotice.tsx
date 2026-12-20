import type { HostBorrowStatus, ServerSummary } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import { Button } from "@codebot/ui";
import { ComposerNotice } from "@codebot/ui/features/conversation/ComposerNotice";
import { ComposerStackCard } from "@codebot/ui/features/conversation/ComposerStackCard";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, onSettled, Show, untrack } from "solid-js";
import { type MemberWorkNoticeState, memberOfHost, memberWorkNotice } from "./member-work-notice";
import { useServerSettings } from "./server-settings";

const POLL_MS = 20_000;

const WAIT_TITLE = {
  "owner-active": "server.memberNotice.waitOwnerActive",
  "outside-hours": "server.memberNotice.waitOutsideHours",
  never: "server.memberNotice.waitNever",
  paused: "server.memberNotice.waitPaused",
} as const satisfies Record<Exclude<HostBorrowStatus["reason"], "allowed">, AppTextKey>;

export function MemberWorkNotice(props: { server: ServerSummary | null | undefined }) {
  const { openServerSettings } = useServerSettings();
  const [status, setStatus] = createSignal<HostBorrowStatus | null>(null);
  const serverId = () => (memberOfHost(props.server) ? (props.server?.id ?? null) : null);

  function load(id: string | null): void {
    if (id === null) {
      setStatus(null);
      return;
    }
    window.codebot.hostBorrow.getStatus(id).then(
      (next) => {
        if (untrack(serverId) === id) setStatus(next);
      },
      () => setStatus(null),
    );
  }

  createEffect(serverId, (id) => load(id));

  onSettled(() => {
    const timer = window.setInterval(() => load(untrack(serverId)), POLL_MS);
    return () => window.clearInterval(timer);
  });

  const notice = createMemo<MemberWorkNoticeState>(() => (serverId() === null ? null : memberWorkNotice(status())));
  const open = (button: HTMLElement) => {
    const id = serverId();
    if (id !== null) openServerSettings(id, button, "sharing");
  };

  return (
    <ComposerStackCard when={notice()}>
      {(current) => <MemberWorkNoticeCard notice={current()} onOpenAccounts={open} />}
    </ComposerStackCard>
  );
}

export function MemberWorkNoticeCard(props: {
  notice: NonNullable<MemberWorkNoticeState>;
  onOpenAccounts: (button: HTMLElement) => void;
}) {
  const { t } = useText();
  const body = () => {
    const current = props.notice;
    if (current.kind === "no-account") return t("server.memberNotice.noAccountBody");
    if (current.reason === "owner-active")
      return t("server.memberNotice.waitOwnerActiveBody", { count: current.idleMinutes });
    if (current.reason === "outside-hours") return t("server.memberNotice.waitOutsideHoursBody");
    if (current.reason === "paused") return t("server.memberNotice.waitPausedBody");
    return t("server.memberNotice.waitNeverBody");
  };
  const title = () =>
    props.notice.kind === "no-account" ? t("server.memberNotice.noAccountTitle") : t(WAIT_TITLE[props.notice.reason]);
  return (
    <ComposerNotice
      tone={props.notice.kind === "no-account" ? "warning" : "info"}
      title={title()}
      body={body()}
      action={
        <Show when={props.notice.kind === "no-account"}>
          <Button
            variant="outline"
            size="sm"
            type="button"
            onClick={(event) => props.onOpenAccounts(event.currentTarget)}
          >
            {t("server.memberNotice.noAccountAction")}
          </Button>
        </Show>
      }
    />
  );
}
