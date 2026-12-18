import type { ServerSummary } from "@codebot/contracts/ipc";
import { ConfirmDialog, toast } from "@codebot/ui";
import { createEffect, createSignal } from "solid-js";
import { useText } from "../../text";

const LEAVE_TEXT = {
  leave: {
    title: "server.settings.leaveConfirmTitle",
    description: "server.settings.leaveConfirmDescription",
    confirm: "server.settings.leaveTitle",
    pending: "server.settings.leaving",
    done: "server.settings.leftTitle",
  },
  remove: {
    title: "server.settings.removeConfirmTitle",
    description: "server.settings.removeConfirmDescription",
    confirm: "server.settings.removeTitle",
    pending: "server.settings.removing",
    done: "server.settings.removedTitle",
  },
  guest: {
    title: "guest-chat.leave.title",
    description: "guest-chat.leave.description",
    confirm: "guest-chat.leave.confirm",
    pending: "guest-chat.leave.pending",
    done: "guest-chat.leave.done",
  },
  delete: {
    title: "server.local.deleteConfirmTitle",
    description: "server.local.deleteConfirmDescription",
    confirm: "server.rail.delete",
    pending: "server.local.deleting",
    done: "server.local.deletedTitle",
  },
} as const;

export function LeaveServerDialog(props: {
  server: Pick<ServerSummary, "name"> | null;
  onClose: () => void;
  removeOwned?: boolean;
  deleteLocal?: boolean;
  guestChatName?: string | null | undefined;
  onLeave: () => Promise<void>;
  restoreFocusTarget?: HTMLElement | null | undefined;
}) {
  const { t, errorMessage } = useText();
  const [error, setError] = createSignal<string | null>(null);
  createEffect(
    () => props.server !== null,
    (open) => {
      if (open) setError(null);
    },
  );
  const mode = () =>
    props.guestChatName ? "guest" : props.deleteLocal ? "delete" : props.removeOwned ? "remove" : "leave";
  const shownName = () => props.guestChatName ?? props.server?.name ?? "";
  function close(): void {
    setError(null);
    props.onClose();
  }
  return (
    <ConfirmDialog
      open={props.server !== null}
      initialFocus="cancel"
      restoreFocusTarget={props.restoreFocusTarget}
      title={t(LEAVE_TEXT[mode()].title, { name: shownName() })}
      description={t(LEAVE_TEXT[mode()].description)}
      confirmLabel={t(LEAVE_TEXT[mode()].confirm)}
      pendingLabel={t(LEAVE_TEXT[mode()].pending)}
      error={error() ?? undefined}
      onCancel={close}
      onConfirm={async () => {
        const name = shownName();
        const done = LEAVE_TEXT[mode()].done;
        setError(null);
        try {
          await props.onLeave();
        } catch (failure) {
          setError(
            errorMessage(failure, t(props.guestChatName ? "guest-chat.leave.failed" : "server.settings.actionFailed")),
          );
          return;
        }
        close();
        toast.success(t(done, { name }));
      }}
    />
  );
}
