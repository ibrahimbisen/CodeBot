import type { MemoryHistoryHours, MemoryPart, MemoryRoleKind, MemoryUsage } from "@codebot/contracts/ipc";
import { MEMORY_HISTORY_HOURS } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import {
  Badge,
  Button,
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemTitle,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  SettingsSection,
  SlidingTabs,
  Text,
} from "@codebot/ui";
import {
  Area,
  AreaChart,
  CartesianGrid,
  ChartContainer,
  ChartTooltip,
  ChartTooltipContent,
  type TooltipContentProps,
  XAxis,
  YAxis,
} from "@codebot/ui/chart";
import { createMemo, For, Show, untrack } from "solid-js";
import { useText } from "../../text";

export const ALL_MEMORY_PARTS = "all";

const RANGE_KEY = {
  1: "memoryUsage.history.hour",
  24: "memoryUsage.history.day",
  168: "memoryUsage.history.week",
} as const satisfies Record<MemoryHistoryHours, AppTextKey>;

const PART_KEY = {
  app: "memoryUsage.part.app",
  windows: "memoryUsage.part.windows",
  graphics: "memoryUsage.part.graphics",
  browser: "memoryUsage.part.browser",
  "shared-agents": "memoryUsage.part.sharedAgents",
  "dev-servers": "memoryUsage.part.devServers",
  servers: "memoryUsage.part.servers",
  other: "memoryUsage.part.other",
} as const satisfies Record<Exclude<MemoryPart["kind"], "agent">, AppTextKey>;

const ROLE_KEY = {
  main: "memoryUsage.role.main",
  tools: "memoryUsage.role.tools",
  "dev-server": "memoryUsage.role.devServer",
} as const satisfies Record<MemoryRoleKind, `memoryUsage.role.${string}`>;

const SHOWN_CHANGE_BYTES = 10 * 1024 ** 2;

function usePartNames() {
  const { t, format } = useText();
  const agentNames = (part: MemoryPart) => part.agents.map((agent) => agent.name ?? t("memoryUsage.part.agentUnknown"));
  return {
    title: (part: MemoryPart) => (part.kind === "agent" ? format.list(agentNames(part)) : t(PART_KEY[part.kind])),
    sharedBy: (part: MemoryPart) =>
      part.kind === "shared-agents" && part.agents.length > 0
        ? t("memoryUsage.part.sharedBy", { agents: format.list(agentNames(part)) })
        : null,
  };
}

function MemoryPartRow(props: { part: MemoryPart }) {
  const { t, format } = useText();
  const names = usePartNames();
  const details = () => {
    const part = props.part;
    const roles = part.roles.length > 1;
    return [
      names.sharedBy(part),
      t("memoryUsage.processes", { count: part.processCount }),
      ...(roles ? part.roles.map((role) => t(ROLE_KEY[role.kind], { size: format.fileSize(role.bytes) })) : []),
      ...(!roles && part.programs.length > 1
        ? part.programs.map((program) =>
            t("memoryUsage.program", { name: program.name, size: format.fileSize(program.bytes) }),
          )
        : []),
    ]
      .filter((detail) => detail !== null)
      .join(" · ");
  };
  const change = () => {
    const bytes = props.part.hourChangeBytes;
    if (bytes === null || Math.abs(bytes) < SHOWN_CHANGE_BYTES) return null;
    return t(bytes > 0 ? "memoryUsage.grew" : "memoryUsage.shrank", { size: format.fileSize(Math.abs(bytes)) });
  };
  return (
    <Item class="settings-modal-row" role="listitem">
      <ItemContent>
        <ItemTitle class="memory-usage-name">
          {names.title(props.part)}
          <Show when={props.part.possibleLeak}>
            <Badge variant="warning-light">{t("memoryUsage.leak.badge")}</Badge>
          </Show>
        </ItemTitle>
        <ItemDescription>{details()}</ItemDescription>
        <Show when={props.part.possibleLeak}>
          {(leak) => (
            <ItemDescription>
              {t(leak().whileIdle ? "memoryUsage.leak.idle" : "memoryUsage.leak.working", {
                size: format.fileSize(leak().growthBytes),
                minutes: format.number(leak().minutes),
              })}
            </ItemDescription>
          )}
        </Show>
      </ItemContent>
      <ItemActions class="memory-usage-size">
        <span>{format.fileSize(props.part.bytes)}</span>
        <Show when={change()}>{(label) => <Text tone="muted">{label()}</Text>}</Show>
      </ItemActions>
    </Item>
  );
}

function MemoryChart(props: { usage: MemoryUsage; hours: MemoryHistoryHours; part: string; partName: string }) {
  const { t, format } = useText();
  const rows = createMemo(() => {
    const { at, parts } = props.usage.history;
    const shown = props.part === ALL_MEMORY_PARTS ? parts : parts.filter((part) => part.id === props.part);
    return at.map((time, index) => {
      const sizes = shown.flatMap((part) => part.bytes[index] ?? []);
      return { time, bytes: sizes.length > 0 ? sizes.reduce((sum, size) => sum + size, 0) : null };
    });
  });
  const moment = (time: number) =>
    format.date(
      time,
      props.hours === 168
        ? { weekday: "short", hour: "numeric", minute: "2-digit" }
        : { hour: "numeric", minute: "2-digit" },
    );
  const label = () => t("memoryUsage.history.chart", { part: props.partName });
  const chartTitle = untrack(() => t("memoryUsage.history.title"));
  return (
    <ChartContainer label={label()}>
      <AreaChart
        data={rows()}
        margin={{ top: 12, right: 12, bottom: 0, left: 0 }}
        accessibilityLayer
        role="img"
        tabIndex={0}
        aria-label={chartTitle}
      >
        <CartesianGrid vertical={false} stroke="var(--codebot-border-strong)" />
        <XAxis
          dataKey="time"
          type="number"
          domain={["dataMin", "dataMax"]}
          tickLine={false}
          axisLine={false}
          minTickGap={48}
          tickMargin={12}
          stroke="var(--codebot-text-muted)"
          tickFormatter={(value) => moment(Number(value))}
        />
        <YAxis
          tickLine={false}
          axisLine={false}
          width="auto"
          tickCount={4}
          interval={0}
          stroke="var(--codebot-text-muted)"
          tickFormatter={(value) => format.fileSize(Number(value))}
        />
        <ChartTooltip
          cursor={{ stroke: "var(--codebot-text-muted)", strokeWidth: 1 }}
          content={(contentProps: TooltipContentProps) => (
            <ChartTooltipContent
              {...contentProps}
              label={moment(Number(contentProps.label))}
              formatValue={format.fileSize}
            />
          )}
        />
        <Area
          dataKey="bytes"
          type="monotone"
          stroke="var(--codebot-accent)"
          fill="var(--codebot-accent)"
          fillOpacity={0.12}
          strokeWidth={2}
          connectNulls={false}
          isAnimationActive={false}
        />
      </AreaChart>
    </ChartContainer>
  );
}

export interface MemoryUsageReportProps {
  usage: MemoryUsage;
  hours: MemoryHistoryHours;
  part: string;
  copying: boolean;
  onHoursChange: (hours: MemoryHistoryHours) => void;
  onPartChange: (part: string) => void;
  onCopyReport: () => void;
}

export function MemoryUsageReport(props: MemoryUsageReportProps) {
  const { t, format } = useText();
  const names = usePartNames();
  const partIds = createMemo(() => [ALL_MEMORY_PARTS, ...props.usage.parts.map((part) => part.id)]);
  const shownPart = () => (partIds().includes(props.part) ? props.part : ALL_MEMORY_PARTS);
  const partName = (id: string) => {
    const part = props.usage.parts.find((candidate) => candidate.id === id);
    return part ? names.title(part) : t("memoryUsage.history.all");
  };
  return (
    <>
      <SettingsSection title={t("memoryUsage.total.title")}>
        <ItemGroup class="settings-modal-card">
          <Item class="settings-modal-row">
            <ItemContent>
              <ItemTitle class="memory-usage-total">{format.fileSize(props.usage.bytes)}</ItemTitle>
              <ItemDescription>
                {t("memoryUsage.total.share", {
                  count: props.usage.processCount,
                  share: format.percent(props.usage.bytes / Math.max(props.usage.computerBytes, 1)),
                  memory: format.fileSize(props.usage.computerBytes),
                })}
              </ItemDescription>
              <Show when={props.usage.measure === "resident"}>
                <ItemDescription>{t("memoryUsage.measure.resident")}</ItemDescription>
              </Show>
              <ItemDescription>{t("memoryUsage.copyHint")}</ItemDescription>
            </ItemContent>
            <ItemActions>
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={props.copying}
                onClick={() => props.onCopyReport()}
              >
                {t("memoryUsage.copyReport")}
              </Button>
            </ItemActions>
          </Item>
        </ItemGroup>
      </SettingsSection>

      <SettingsSection title={t("memoryUsage.parts.title")} description={t("memoryUsage.parts.leakRule")}>
        <ItemGroup class="settings-modal-card" data-settings-row="memoryUsage.parts.title">
          <For each={props.usage.parts} keyed={(part) => part.id}>
            {(part) => <MemoryPartRow part={part()} />}
          </For>
        </ItemGroup>
      </SettingsSection>

      <SettingsSection title={t("memoryUsage.history.title")} description={t("memoryUsage.history.description")}>
        <div class="memory-usage-history" data-settings-row="memoryUsage.history.title">
          <div class="memory-usage-controls">
            <SlidingTabs.Root
              value={String(props.hours)}
              onChange={(value) => {
                const hours = MEMORY_HISTORY_HOURS.find((candidate) => String(candidate) === value);
                if (hours) props.onHoursChange(hours);
              }}
            >
              <SlidingTabs.List aria-label={t("memoryUsage.history.range")}>
                <For each={MEMORY_HISTORY_HOURS}>
                  {(hours) => <SlidingTabs.Trigger value={String(hours)}>{t(RANGE_KEY[hours])}</SlidingTabs.Trigger>}
                </For>
              </SlidingTabs.List>
            </SlidingTabs.Root>
            <Select<string>
              class="settings-modal-select"
              options={partIds()}
              value={shownPart()}
              onChange={(part) => part && props.onPartChange(part)}
              placement="bottom-end"
              itemComponent={(itemProps) => (
                <SelectItem item={itemProps.item}>{partName(itemProps.item.rawValue)}</SelectItem>
              )}
            >
              <SelectTrigger size="sm" aria-label={t("memoryUsage.history.part")}>
                <SelectValue<string>>{(state) => partName(state.selectedOption())}</SelectValue>
              </SelectTrigger>
              <SelectContent />
            </Select>
          </div>
          <Show
            when={props.usage.history.at.length > 0}
            fallback={<Text tone="muted">{t("memoryUsage.history.empty")}</Text>}
          >
            <MemoryChart usage={props.usage} hours={props.hours} part={shownPart()} partName={partName(shownPart())} />
          </Show>
        </div>
      </SettingsSection>
    </>
  );
}
