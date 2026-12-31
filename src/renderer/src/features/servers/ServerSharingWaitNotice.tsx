import type { HostBorrowReason, HostBorrowStatus } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import { Button, Hourglass } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createEffect, createSignal, onSettled, Show, untrack } from "solid-js";
import { pollWhileVisible } from "../../poll-while-visible";

const POLL_MS = 20_000;

const WAIT_TEXT = {
  allowed: "server.sharing.waitNotice",
  "owner-active": "server.sharing.waitNotice",
  "outside-hours": "server.sharing.waitNoticeHours",
  never: "server.sharing.waitNoticeNever",
  paused: "server.sharing.waitNoticePaused",
} as const satisfies Record<HostBorrowReason, AppTextKey>;

export function ServerSharingWaitNotice(props: { serverId: string | null; onOpen: (button: HTMLElement) => void }) {
  const { t } = useText();
  const [status, setStatus] = createSignal<HostBorrowStatus | null>(null);

  function load(serverId: string | null): void {
    if (serverId === null) {
      setStatus(null);
      return;
    }
    window.codebot.hostBorrow.getStatus(serverId).then(
      (next) => {
        if (untrack(() => props.serverId) === serverId) setStatus(next);
      },
      () => setStatus(null),
    );
  }

  createEffect(
    () => props.serverId,
    (serverId) => load(serverId),
  );

  onSettled(() => pollWhileVisible(() => load(untrack(() => props.serverId)), POLL_MS));

  return (
    <Show when={status()?.borrowable === false ? status() : null}>
      {(current) => (
        <div class="project-status-sharing" role="status">
          <Button
            variant="ghost"
            class="project-status-entry"
            title={t(
              current().reason === "owner-active"
                ? "server.sharing.reasonOwnerActive"
                : current().reason === "outside-hours"
                  ? "server.sharing.reasonOutsideHours"
                  : current().reason === "paused"
                    ? "server.sharing.reasonPaused"
                    : "server.sharing.reasonNever",
            )}
            onClick={(event) => props.onOpen(event.currentTarget)}
          >
            <Hourglass />
            <span class="project-status-entry-text">{t(WAIT_TEXT[current().reason])}</span>
          </Button>
        </div>
      )}
    </Show>
  );
}
