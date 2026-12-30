import type { HostBorrowOverview } from "@codebot/contracts/ipc";
import { Button, UserCheck } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createEffect, createSignal, onSettled, Show, untrack } from "solid-js";
import { pollWhileVisible } from "../../poll-while-visible";

const POLL_MS = 20_000;

export function ServerSharingNotice(props: { serverId: string | null; onOpen: (button: HTMLElement) => void }) {
  const { t } = useText();
  const [overview, setOverview] = createSignal<HostBorrowOverview | null>(null);
  const [stopping, setStopping] = createSignal(false);

  function load(serverId: string | null): void {
    if (serverId === null) {
      setOverview(null);
      return;
    }
    window.codebot.hostBorrow.getOverview(serverId).then(
      (next) => {
        if (untrack(() => props.serverId) === serverId) setOverview(next);
      },
      () => setOverview(null),
    );
  }

  createEffect(
    () => props.serverId,
    (serverId) => load(serverId),
  );

  onSettled(() => pollWhileVisible(() => load(untrack(() => props.serverId)), POLL_MS));

  const borrowers = () => overview()?.members.filter((member) => member.runningAgentIds.length > 0) ?? [];

  function stopAll(): void {
    const serverId = props.serverId;
    if (serverId === null || stopping()) return;
    setStopping(true);
    void window.codebot.hostBorrow
      .stopAll(serverId)
      .catch(() => undefined)
      .finally(() => {
        setStopping(false);
        load(serverId);
      });
  }

  return (
    <Show when={borrowers().length > 0}>
      <div class="project-status-sharing" role="status">
        <Button variant="ghost" class="project-status-entry" onClick={(event) => props.onOpen(event.currentTarget)}>
          <UserCheck />
          <span class="project-status-entry-text">
            {t("server.sharing.notice", { count: borrowers().length, name: borrowers()[0]?.name ?? "" })}
          </span>
        </Button>
        <Button variant="destructive-ghost" size="sm" loading={stopping()} onClick={stopAll}>
          {t("server.sharing.stopAll")}
        </Button>
      </div>
    </Show>
  );
}
