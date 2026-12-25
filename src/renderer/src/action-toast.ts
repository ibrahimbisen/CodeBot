import { type ExternalToast, toast } from "@codebot/ui";
import { playActionSound } from "./action-sounds";

type ToastMessage = Parameters<typeof toast>[0];
type Outcome = "success" | "warning" | "error";

function showOutcome(outcome: Outcome) {
  return (message: ToastMessage, data?: ExternalToast): string | number => {
    const open = new Set(toast.getToasts().map((item) => item.id));
    const id = toast[outcome](message, data);
    if (data?.id !== undefined || !open.has(id)) playActionSound(outcome, { emphasis: "subtle" });
    return id;
  };
}

export const actionToast = {
  success: showOutcome("success"),
  warning: showOutcome("warning"),
  error: showOutcome("error"),
};
