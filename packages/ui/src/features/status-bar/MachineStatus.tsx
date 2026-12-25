import type { LocalModelServerGpu, LocalModelServerKind, LocalModelServerStatus } from "@codebot/contracts/ipc";
import { gpuMemoryRatio } from "@codebot/contracts/ipc";
import type { AppTextKey, AppTranslate } from "@codebot/i18n";
import { Progress, Text } from "@codebot/ui";
import { For, Show } from "solid-js";
import { useText } from "../../text";

export const MACHINE_KIND_KEYS = {
  ollama: "statusBar.machine.kind.ollama",
  lmstudio: "statusBar.machine.kind.lmstudio",
  vllm: "statusBar.machine.kind.vllm",
  openai: "statusBar.machine.kind.openai",
} as const satisfies Record<LocalModelServerKind, AppTextKey>;

export function machineFacts(status: LocalModelServerStatus, t: AppTranslate): string[] {
  const parts: string[] = [];
  if (status.kind) {
    const name = t(MACHINE_KIND_KEYS[status.kind]);
    parts.push(status.version ? `${name} ${status.version}` : name);
  }
  if (status.state === "online" && status.responseMs !== null)
    parts.push(t("statusBar.machine.response", { ms: Math.round(status.responseMs) }));
  if (status.hasApiKey) parts.push(t("statusBar.machine.keySet"));
  return parts;
}

export function MachineStatusDetails(props: { status: LocalModelServerStatus }) {
  const { t, format, sourceText } = useText();
  const status = () => props.status;
  const time = (ms: number) =>
    format.date(new Date(ms), { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
  const footnote = () => {
    const checkedAt = status().checkedAt;
    const lastOnlineAt = status().lastOnlineAt;
    if (status().state === "online")
      return checkedAt === null ? "" : t("statusBar.machine.checked", { time: time(checkedAt) });
    return lastOnlineAt === null
      ? t("statusBar.machine.neverOnline")
      : t("statusBar.machine.lastOnline", { time: time(lastOnlineAt) });
  };
  return (
    <>
      <Show when={status().error !== null && status().state !== "online"}>
        <Text variant="caption" class="status-machine-error" role="status">
          {sourceText(status().error ?? "")}
        </Text>
      </Show>
      <Show when={status().state === "online"}>
        <Show
          when={(status().gpus?.length ?? 0) > 0}
          fallback={
            <Text tone="muted" variant="caption">
              {status().gpuError
                ? t("statusBar.machine.gpuError", { error: sourceText(status().gpuError ?? "") })
                : t("statusBar.machine.gpuNone")}
            </Text>
          }
        >
          <ul class="status-gpu-list">
            <For each={status().gpus ?? []}>
              {(gpu) => <GpuRow gpu={gpu} many={(status().gpus?.length ?? 0) > 1} />}
            </For>
          </ul>
        </Show>
        <Show when={status().loadedModels !== null}>
          <div class="status-models">
            <span class="status-subheading">{t("statusBar.machine.loadedModels")}</span>
            <Show
              when={(status().loadedModels?.length ?? 0) > 0}
              fallback={
                <Text tone="muted" variant="caption">
                  {t("statusBar.machine.noModels")}
                </Text>
              }
            >
              <ul class="status-model-list">
                <For each={status().loadedModels ?? []}>
                  {(model) => (
                    <li class="status-model">
                      <span class="status-model-name">{model.name}</span>
                      <Show when={model.vramBytes ?? model.sizeBytes}>
                        {(size) => <span class="status-model-size">{format.fileSize(size())}</span>}
                      </Show>
                    </li>
                  )}
                </For>
              </ul>
            </Show>
          </div>
        </Show>
        <MetricsLine status={status()} />
      </Show>
      <Show when={footnote()}>
        <Text tone="muted" variant="caption">
          {footnote()}
        </Text>
      </Show>
    </>
  );
}

function MetricsLine(props: { status: LocalModelServerStatus }) {
  const { t, format } = useText();
  const text = () => {
    const metric = (id: string) => props.status.metrics.find((entry) => entry.id === id)?.value;
    const parts: string[] = [];
    const cache = metric("kvCacheUsage");
    if (cache !== undefined) parts.push(t("statusBar.machine.kvCache", { percent: format.percent(cache / 100) }));
    const running = metric("requestsRunning");
    const waiting = metric("requestsWaiting");
    if (running !== undefined || waiting !== undefined)
      parts.push(t("statusBar.machine.requests", { running: running ?? 0, waiting: waiting ?? 0 }));
    return parts.join(" · ");
  };
  return (
    <Show when={text()}>
      <Text tone="muted" variant="caption">
        {text()}
      </Text>
    </Show>
  );
}

function Gauge(props: { name: string; percent: number; value: string }) {
  return (
    <div class="status-gauge">
      <span class="status-gauge-name">{props.name}</span>
      <Progress class="status-gauge-bar" value={props.percent} aria-label={props.name} />
      <span class="status-gauge-value">{props.value}</span>
    </div>
  );
}

function GpuRow(props: { gpu: LocalModelServerGpu; many: boolean }) {
  const { t, format } = useText();
  const ratio = () => gpuMemoryRatio(props.gpu);
  const title = () =>
    props.gpu.name ?? (props.many ? t("statusBar.machine.gpuLabel", { index: props.gpu.index }) : null);
  return (
    <li class="status-gpu">
      <Show when={title()}>{(name) => <span class="status-subheading">{name()}</span>}</Show>
      <Show when={props.gpu.utilizationPercent !== null}>
        <Gauge
          name={t("statusBar.machine.gpuLoad")}
          percent={props.gpu.utilizationPercent ?? 0}
          value={format.percent((props.gpu.utilizationPercent ?? 0) / 100)}
        />
      </Show>
      <Show when={ratio() !== null}>
        <Gauge
          name={t("statusBar.machine.gpuMemoryLabel")}
          percent={(ratio() ?? 0) * 100}
          value={t("statusBar.machine.gpuMemory", {
            used: format.fileSizeAmount(props.gpu.memoryUsedBytes ?? 0, props.gpu.memoryTotalBytes ?? 0),
            total: format.fileSize(props.gpu.memoryTotalBytes ?? 0),
          })}
        />
      </Show>
    </li>
  );
}
