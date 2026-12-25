import type { ChatRewindOffer } from "@codebot/contracts/ipc";
import { ConfirmDialog } from "@codebot/ui";
import type { AgentMessage } from "@codebot/ui/data";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createEffect, createSignal } from "solid-js";
import type { ConversationRewind } from "./conversation-rewind";

export interface RewindDraft {
  apply: () => void;
  discard: () => void;
}

export function RewindMessageDialog(props: {
  rewind: ConversationRewind | undefined;
  prepareDraft: (message: AgentMessage) => Promise<RewindDraft>;
  onDone: () => void;
}): JSX.Element {
  const { t, errorMessage } = useText();
  const [plan, setPlan] = createSignal<ChatRewindOffer | null>(null);
  const [error, setError] = createSignal<string | undefined>();
  const target = () => props.rewind?.target() ?? null;
  let request = 0;

  createEffect(
    () => ({ message: target(), rewind: props.rewind }),
    ({ message, rewind }) => {
      const mine = ++request;
      setPlan(null);
      setError(undefined);
      if (!message || !rewind) return;
      rewind.plan(message).then(
        (next) => {
          if (mine === request) setPlan(next);
        },
        (failure: unknown) => {
          if (mine === request) setError(errorMessage(failure, t("chat.rewind.failed")));
        },
      );
    },
  );

  const description = () => {
    const current = plan();
    if (!current) return error() ? undefined : t("chat.rewind.loading");
    return [
      current.laterMessages > 0 ? t("chat.rewind.later", { count: current.laterMessages }) : t("chat.rewind.noLater"),
      t("chat.rewind.notUndone"),
      ...(current.working ? [t("chat.rewind.working")] : []),
      ...(current.stoppingHelpers > 0 ? [t("chat.rewind.helpersStop", { count: current.stoppingHelpers })] : []),
      ...(current.pausesWork ? [t("chat.rewind.pauses")] : []),
      t("chat.rewind.draft"),
    ].join(" ");
  };

  const close = () => {
    request += 1;
    props.rewind?.close();
  };

  const confirm = async () => {
    const message = target();
    const rewind = props.rewind;
    if (!message || !rewind || !plan()) return;
    setError(undefined);
    let draft: RewindDraft | undefined;
    try {
      draft = await props.prepareDraft(message);
      await rewind.run(message);
      draft.apply();
      props.onDone();
      close();
    } catch (failure) {
      draft?.discard();
      setError(errorMessage(failure, t("chat.rewind.failed")));
    }
  };

  return (
    <ConfirmDialog
      open={target() !== null}
      onCancel={close}
      onConfirm={confirm}
      tone="default"
      title={t("chat.rewind.title")}
      description={description()}
      confirmLabel={t("chat.rewind.confirm")}
      pendingLabel={t("chat.rewind.pending")}
      error={error()}
      initialFocus="cancel"
    />
  );
}
