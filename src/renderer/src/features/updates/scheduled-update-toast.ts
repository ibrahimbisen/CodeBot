import type { UpdateStatus } from "@codebot/contracts/ipc";
import { classifyFailure } from "@codebot/telemetry";
import { toast } from "@codebot/ui";
import { scheduledRestartText } from "@codebot/ui/features/updates/restart-reasons";
import { currentText } from "@codebot/ui/text";
import { type Accessor, createEffect, onCleanup } from "solid-js";
import { actionToast } from "../../action-toast";

const TOAST_ID = "scheduled-app-update";

export function createScheduledUpdateToast(options: {
  status: Accessor<UpdateStatus>;
  cancel: () => Promise<void>;
}): void {
  createEffect(
    () => {
      const restart = options.status().scheduledRestart;
      return restart && options.status().phase !== "installing"
        ? {
            requestedBy: restart.requestedBy,
            description: scheduledRestartText(restart, { t: currentText().t, list: currentText().format.list }),
          }
        : null;
    },
    (restart) => {
      if (!restart) {
        toast.dismiss(TOAST_ID);
        return;
      }
      const { t } = currentText();
      const title =
        restart.requestedBy === null
          ? t("update.scheduled.automaticTitle")
          : t("update.scheduled.title", { name: restart.requestedBy });
      toast(title, {
        id: TOAST_ID,
        description: restart.description,
        duration: Number.POSITIVE_INFINITY,
        dismissible: false,
        action: {
          label: t("update.scheduled.cancel"),
          onClick: () => {
            options.cancel().catch((error: unknown) => {
              const text = currentText();
              actionToast.error(text.errorMessage(error, text.t("update.scheduled.cancelFailed")), {
                report: { operation: "update", source: "action", cause_code: classifyFailure(error) },
              });
            });
          },
        },
      });
    },
  );
  onCleanup(() => toast.dismiss(TOAST_ID));
}
