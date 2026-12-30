import type { ComputerUsageAgent } from "@codebot/contracts/ipc";
import { MACHINE_USAGE_LIMITS } from "@codebot/contracts/team-protocol/machine-usage-v1";
import type { AppTextKey } from "@codebot/i18n";
import { bloubAvatarProfile } from "@codebot/ui/bloub-avatar";
import { AgentAvatar } from "@codebot/ui/features/agents/AgentAvatar";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createMemo, For, Match, Show, Switch } from "solid-js";
import {
  type ComputerUsageMetric,
  type ComputerUsageRow,
  type ComputerUsageState,
  computerUsageRows,
} from "./computer-usage-model";
import "./computer-usage.css";

const SHOWN_NAMES = 2;

const KIND_TEXT = {
  "other-agents": "remoteDesktop.computers.usage.otherAgents",
  app: "remoteDesktop.computers.usage.app",
  rest: "remoteDesktop.computers.usage.rest",
  free: "remoteDesktop.computers.usage.free",
} as const satisfies Partial<Record<ComputerUsageRow["kind"], AppTextKey>>;

const LIST_TEXT = {
  cpu: "remoteDesktop.computers.usage.cpuList",
  memory: "remoteDesktop.computers.usage.memoryList",
} as const;

function agentColor(agent: ComputerUsageAgent | undefined): string {
  const look = agent?.look;
  return bloubAvatarProfile(look?.avatarSeed ?? agent?.id ?? "agent", look?.avatarHue ?? null, look?.avatarColor).color;
}

function rowColor(row: ComputerUsageRow): Record<string, string> {
  return row.kind === "agent" || row.kind === "shared" ? { "--computer-usage-color": agentColor(row.agents[0]) } : {};
}

export function ComputerUsageView(props: {
  name: string;
  state: ComputerUsageState;
  metric: ComputerUsageMetric;
  picture?: ((agentId: string) => string | null) | undefined;
}): JSX.Element {
  const { t, format } = useText();
  const usage = () => (props.state.kind === "reading" ? props.state.usage : null);
  const division = () => usage()?.[props.metric] ?? null;
  const rows = createMemo(() => {
    const current = division();
    return current ? computerUsageRows(current) : [];
  });

  function label(row: ComputerUsageRow): string {
    if (row.kind !== "agent" && row.kind !== "shared") return t(KIND_TEXT[row.kind]);
    const names = row.agents.map((agent) => agent.name || t("remoteDesktop.computers.usage.unnamed"));
    if (row.kind === "agent") return names[0] ?? t("remoteDesktop.computers.usage.unnamed");
    const more = names.length - SHOWN_NAMES;
    return more > 0
      ? t("remoteDesktop.computers.usage.sharedMore", {
          agents: names.slice(0, SHOWN_NAMES).join(", "),
          count: more,
        })
      : t("remoteDesktop.computers.usage.shared", { agents: format.list(names) });
  }

  function amount(row: ComputerUsageRow): string {
    const percent = row.percent === 0 ? t("remoteDesktop.computers.usage.tiny") : format.percent(row.percent / 100);
    const total = usage()?.memoryTotalBytes;
    return props.metric === "memory" && total
      ? t("remoteDesktop.computers.usage.memoryAmount", {
          size: format.fileSize(Math.round((total * row.share) / MACHINE_USAGE_LIMITS.whole)),
          percent,
        })
      : percent;
  }

  return (
    <div class="computer-usage">
      <Switch>
        <Match when={props.state.kind === "loading"}>
          <div class="computer-usage-bar" data-loading="" aria-hidden="true">
            <span class="computer-usage-segment" data-kind="free" style={{ "flex-grow": 1 }} />
          </div>
          <p class="computer-usage-note" role="status">
            {t("remoteDesktop.computers.usage.loading")}
          </p>
        </Match>
        <Match when={rows().length > 0}>
          <div class="computer-usage-bar" aria-hidden="true">
            <For each={rows()} keyed={(row) => row.id}>
              {(row) => (
                <span
                  class="computer-usage-segment"
                  data-kind={row().kind}
                  style={{ ...rowColor(row()), "flex-grow": row().share }}
                />
              )}
            </For>
          </div>
          <ul class="computer-usage-list" aria-label={t(LIST_TEXT[props.metric], { name: props.name })}>
            <For each={rows()} keyed={(row) => row.id}>
              {(row) => (
                <li class="computer-usage-row" data-kind={row().kind} style={rowColor(row())}>
                  <span class="computer-usage-swatch" aria-hidden="true" />
                  <span class="computer-usage-label" title={label(row())}>
                    <Show when={row().kind === "agent" ? row().agents[0] : undefined}>
                      {(agent) => (
                        <span class="computer-usage-avatar" aria-hidden="true">
                          <AgentAvatar
                            seed={agent().look?.avatarSeed ?? agent().id}
                            hue={agent().look?.avatarHue ?? null}
                            color={agent().look?.avatarColor}
                            url={props.picture?.(agent().id) ?? null}
                            motion="idle"
                          />
                        </span>
                      )}
                    </Show>
                    <span class="computer-usage-name">{label(row())}</span>
                    <Show when={row().programs.length > 0}>
                      <span class="computer-usage-programs">{format.list(row().programs)}</span>
                    </Show>
                  </span>
                  <span class="computer-usage-amount">{amount(row())}</span>
                </li>
              )}
            </For>
          </ul>
        </Match>
        <Match when={usage()}>
          <p class="computer-usage-note">{t("remoteDesktop.computers.usage.unavailable")}</p>
        </Match>
      </Switch>
    </div>
  );
}
