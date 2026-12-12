import { ConfirmDialog } from "@codebot/ui";
import type { AgentMessage } from "@codebot/ui/data";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createEffect, createSignal } from "solid-js";
import type { ConversationRewind, ConversationRewindPlan } from "./conversation-rewind";

export function RewindMessageDialog(props: {
  message: AgentMessage | null;
  rewind: ConversationRewind | undefined;
  onClose: () => void;
}): JSX.Element {
  const { t, format, errorMessage } = useText();
  const [plan, setPlan] = createSignal<ConversationRewindPlan | null>(null);
  const [error, setError] = createSignal<string | undefined>();
  let request = 0;
  let planned: Promise<ConversationRewindPlan> | null = null;

  createEffect(
    () => props.message,
    (message) => {
      const mine = ++request;
      setPlan(null);
      setError(undefined);
      planned = null;
      const rewind = props.rewind;
      if (!message || !rewind) return;
      const loading = rewind.plan(message);
      planned = loading;
      loading.then(
        (next) => {
          if (mine === request) setPlan(next);
        },
        (failure: unknown) => {
          if (mine !== request) return;
          setError(errorMessage(failure, t("chat.rewind.failed")));
        },
      );
    },
  );

  const description = () => {
    const current = plan();
    if (!current) return t("chat.rewind.loading");
    const checkpoint = current.checkpoint;
    if (!checkpoint) return t("chat.rewind.chatOnly");
    return t("chat.rewind.withFiles", {
      time: format.date(checkpoint.createdAt, { dateStyle: "medium", timeStyle: "medium" }),
    });
  };

  const close = () => {
    request += 1;
    planned = null;
    setError(undefined);
    props.onClose();
  };

  const confirm = async () => {
    const message = props.message;
    const rewind = props.rewind;
    const loading = planned;
    if (!message || !rewind || !loading) return;
    setError(undefined);
    try {
      await rewind.run(message, await loading);
      close();
    } catch (failure) {
      setError(errorMessage(failure, t("chat.rewind.failed")));
    }
  };

  return (
    <ConfirmDialog
      open={props.message !== null}
      onCancel={close}
      onConfirm={confirm}
      title={t("chat.rewind.title")}
      description={description()}
      confirmLabel={t("chat.rewind.confirm")}
      pendingLabel={t("chat.rewind.pending")}
      error={error()}
      initialFocus="cancel"
    />
  );
}
