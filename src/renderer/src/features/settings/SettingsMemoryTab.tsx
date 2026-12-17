import type { MemoryHistoryHours, MemoryUsage } from "@codebot/contracts/ipc";
import { Alert, AlertDescription, Text, toast } from "@codebot/ui";
import { ALL_MEMORY_PARTS, MemoryUsageReport } from "@codebot/ui/features/settings/MemoryUsageReport";
import { useText } from "@codebot/ui/text";
import { createEffect, createSignal, Show } from "solid-js";
import { writeClipboardText } from "../../clipboard";

const REFRESH_MS = 10_000;

export function SettingsMemoryTab() {
  const { t, errorMessage } = useText();
  const [usage, setUsage] = createSignal<MemoryUsage | null>(null);
  const [failure, setFailure] = createSignal<string | null>(null);
  const [hours, setHours] = createSignal<MemoryHistoryHours>(24);
  const [part, setPart] = createSignal(ALL_MEMORY_PARTS);
  const [copying, setCopying] = createSignal(false);

  createEffect(hours, (range) => {
    let stopped = false;
    let timer: number | undefined;
    const refresh = async () => {
      try {
        const next = await window.codebot.memoryUsage.read({ hours: range });
        if (stopped) return;
        setUsage(next);
        setFailure(null);
      } catch (error) {
        if (stopped) return;
        setFailure(errorMessage(error, t("memoryUsage.loadFailed")));
      }
      timer = window.setTimeout(refresh, REFRESH_MS);
    };
    void refresh();
    return () => {
      stopped = true;
      window.clearTimeout(timer);
    };
  });

  async function copyReport(): Promise<void> {
    setCopying(true);
    try {
      const report = await window.codebot.memoryUsage.report();
      await writeClipboardText(report.text);
      toast.success(t("memoryUsage.copied"));
    } catch (error) {
      toast.error(errorMessage(error, t("memoryUsage.copyFailed")), { error });
    } finally {
      setCopying(false);
    }
  }

  return (
    <>
      <Show when={failure()}>
        {(message) => (
          <Alert tone="danger" role="alert" report={{ operation: "settings", source: "system", cause_code: "unknown" }}>
            <AlertDescription>{message()}</AlertDescription>
          </Alert>
        )}
      </Show>
      <Show
        when={usage()}
        fallback={
          <Show when={failure() === null}>
            <Text tone="muted">{t("memoryUsage.loading")}</Text>
          </Show>
        }
      >
        {(current) => (
          <MemoryUsageReport
            usage={current()}
            hours={hours()}
            part={part()}
            copying={copying()}
            onHoursChange={setHours}
            onPartChange={setPart}
            onCopyReport={() => void copyReport()}
          />
        )}
      </Show>
    </>
  );
}
