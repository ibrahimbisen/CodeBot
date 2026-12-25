import { classifyFailure, type FailureProperties, type NotificationMetadata } from "@codebot/telemetry";
import { errorReference } from "@codebot/user-errors";
import type { ComponentProps, JSX } from "@solidjs/web";
import { createEffect, omit, onSettled } from "solid-js";
import {
  Toaster as Sonner,
  type ExternalToast as SonnerExternalToast,
  toast as sonnerToast,
  useSonner,
} from "solid-sonner";
import { documentColorScheme } from "./document-color-scheme";
import { ErrorReference } from "./error-reference";
import { CircleCheck, Info, LoaderCircle, OctagonX, TriangleAlert } from "./icons";
import { currentText } from "./text";
import { cx } from "./utils";

export type ToasterProps = ComponentProps<typeof Sonner> & {
  onToastShown?: (metadata: FailureProperties) => void;
  hidden?: boolean;
};
export type ExternalToast = SonnerExternalToast & {
  report?: NotificationMetadata;
  error?: unknown;
  fallback?: string;
};
const reports = new Map<string | number, NotificationMetadata>();
const shown = new Set<string | number>();
const SAME_MOMENT_MS = 1_000;
const PLAIN_MESSAGE_LIMIT = 100;
const plainMessages = new Map<string, { id: string | number; at: number }>();
let promiseId = 0;
function rememberReport(id: string | number, report: NotificationMetadata): void {
  reports.set(id, report);
  while (reports.size > 1_000) {
    const oldest = reports.keys().next();
    if (oldest.done) break;
    reports.delete(oldest.value);
  }
}
function plainMessageKey(
  kind: "error" | "warning",
  message: Parameters<typeof sonnerToast>[0],
  data: SonnerExternalToast,
  reference: string | null,
): string | undefined {
  const { id, action, cancel, onDismiss, onAutoClose, description } = data;
  if (id !== undefined || action || cancel || onDismiss || onAutoClose || typeof message !== "string") return undefined;
  if (description !== undefined && typeof description !== "string") return undefined;
  return JSON.stringify([kind, message, description ?? null, reference]);
}
function openMessage(key: string): { id: string | number; at: number } | undefined {
  const last = plainMessages.get(key);
  return last && sonnerToast.getToasts().some((item) => item.id === last.id) ? last : undefined;
}
function rememberMessage(key: string, id: string | number): void {
  plainMessages.delete(key);
  plainMessages.set(key, { id, at: Date.now() });
  if (plainMessages.size <= PLAIN_MESSAGE_LIMIT) return;
  const oldest = plainMessages.keys().next();
  if (!oldest.done) plainMessages.delete(oldest.value);
}
function outcomeToast(kind: "error" | "warning") {
  return (message: Parameters<typeof sonnerToast>[0], options?: ExternalToast) => {
    const { report, error, fallback, ...data } = options ?? {};
    const reference = error === undefined ? null : errorReference(error);
    if (error !== undefined && fallback !== undefined) data.description ??= currentText().errorMessage(error, fallback);
    const key = plainMessageKey(kind, message, data, reference);
    const open = key === undefined ? undefined : openMessage(key);
    if (open) {
      if (document.hidden || Date.now() - open.at < SAME_MOMENT_MS) return open.id;
      sonnerToast.dismiss(open.id);
    }
    if (reference) data.description = withReference(reference, data.description);
    const id = sonnerToast[kind](message, data);
    if (key !== undefined) rememberMessage(key, id);
    if (report) rememberReport(id, report);
    return id;
  };
}
function withReference(
  reference: string,
  text: SonnerExternalToast["description"],
): SonnerExternalToast["description"] {
  return () => (
    <>
      {typeof text === "function" ? text() : text}
      <ErrorReference reference={reference} />
    </>
  );
}

function promiseToast<T>(
  promise: Parameters<typeof sonnerToast.promise<T>>[0],
  data?: Parameters<typeof sonnerToast.promise<T>>[1] & { report?: NotificationMetadata },
) {
  if (!data) return sonnerToast.promise(promise, data);
  const { report, ...options } = data;
  const id = options.id ?? `codebot-promise-${++promiseId}`;
  const failed = (error: unknown): never => {
    rememberReport(id, {
      operation: report?.operation ?? "other",
      source: report?.source ?? "action",
      cause_code: classifyFailure(error),
    });
    throw error;
  };
  return sonnerToast.promise(typeof promise === "function" ? () => promise().catch(failed) : promise.catch(failed), {
    ...options,
    id,
  });
}
export const toast = Object.assign((...args: Parameters<typeof sonnerToast>) => sonnerToast(...args), sonnerToast, {
  error: outcomeToast("error"),
  warning: outcomeToast("warning"),
  promise: promiseToast,
});

export const TOAST_DURATION = 6_000;

export function Toaster(props: ToasterProps): JSX.Element {
  const { t } = currentText();
  const notifications = useSonner();
  const sonnerProps = omit(props, "onToastShown", "hidden");
  createEffect(
    () => ({ toasts: notifications.toasts(), hidden: props.hidden }),
    ({ toasts, hidden }) => {
      if (!props.onToastShown || hidden) return;
      const current = new Set(sonnerToast.getToasts().map((item) => item.id));
      for (const id of shown)
        if (!current.has(id)) {
          shown.delete(id);
          reports.delete(id);
        }
      const visibleCounts = new Map<string, number>();
      for (const item of toasts) {
        if (item.toasterId !== props.id) continue;
        const position = item.position ?? props.position ?? "top-right";
        const count = visibleCounts.get(position) ?? 0;
        visibleCounts.set(position, count + 1);
        if (count >= (props.visibleToasts ?? 6)) continue;
        if (item.delete || (item.type !== "error" && item.type !== "warning") || shown.has(item.id)) continue;
        shown.add(item.id);
        props.onToastShown?.({
          ...(reports.get(item.id) ?? { operation: "other", source: "system", cause_code: "unknown" }),
          severity: item.type,
          presentation: "toast",
        });
      }
    },
  );
  let layer: HTMLDivElement | undefined;
  onSettled(() => {
    if (!layer) return;
    const markCloseButtons = () => {
      for (const button of layer?.querySelectorAll("[data-close-button]:not([data-cuelume-close])") ?? []) {
        button.setAttribute("data-cuelume-close", "");
        button.setAttribute("data-cuelume-emphasis", "subtle");
      }
    };
    const observer = new MutationObserver(markCloseButtons);
    observer.observe(layer, { childList: true, subtree: true });
    markCloseButtons();
    return () => {
      observer.disconnect();
    };
  });
  return (
    <div ref={layer} data-kb-top-layer="" class={cx("ui-toast-layer", props.hidden && "ui-toast-layer-hidden")}>
      <Sonner
        {...sonnerProps}
        class={cx("ui-toaster", (props.closeButton ?? true) && "ui-toaster-closeable", props.class)}
        theme={props.theme ?? documentColorScheme()}
        position={props.position ?? "top-right"}
        visibleToasts={props.visibleToasts ?? 6}
        duration={props.duration ?? TOAST_DURATION}
        gap={props.gap ?? 8}
        richColors={props.richColors ?? false}
        closeButton={props.closeButton ?? true}
        pauseWhenPageIsHidden={props.pauseWhenPageIsHidden ?? true}
        containerAriaLabel={props.containerAriaLabel ?? t("notification.toast.region")}
        toastOptions={{ closeButtonAriaLabel: t("notification.toast.close"), ...props.toastOptions }}
        icons={{
          success: <CircleCheck class="ui-toast-icon" aria-hidden="true" />,
          info: <Info class="ui-toast-icon" aria-hidden="true" />,
          warning: <TriangleAlert class="ui-toast-icon" aria-hidden="true" />,
          error: <OctagonX class="ui-toast-icon" aria-hidden="true" />,
          loading: <LoaderCircle class="ui-toast-icon ui-toast-loading-icon" aria-hidden="true" />,
          ...props.icons,
        }}
      />
    </div>
  );
}

export type { ToastT } from "solid-sonner";
