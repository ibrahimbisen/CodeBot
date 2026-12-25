import type { MachineLoadReading } from "@codebot/contracts/ipc";
import type { AppTextKey } from "@codebot/i18n";
import {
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
} from "@codebot/ui";
import { MACHINE_PREFERENCES, type MachinePreference } from "@codebot/ui/features/servers/machine-pick";
import { useText } from "@codebot/ui/text";
import { createEffect, createSignal } from "solid-js";
import { machinePreference, setMachinePreference } from "./machine-preferences";

const PREFERENCE_LABEL = {
  prefer: "server.settings.machinePickPrefer",
  normal: "server.settings.machinePickNormal",
  less: "server.settings.machinePickLess",
  manual: "server.settings.machinePickManual",
} as const satisfies Record<MachinePreference, AppTextKey>;

function memoryUsedPercent(load: MachineLoadReading): number | null {
  const { memoryTotalBytes: total, memoryAvailableBytes: free } = load;
  if (total === null || free === null || total <= 0) return null;
  return Math.floor(Math.min(1, Math.max(0, (total - free) / total)) * 100);
}

export function ServerMachinePickSetting(props: {
  serverId: string;
  online: boolean;
  menuMount: HTMLElement | undefined;
}) {
  const { t } = useText();
  const [metrics, setMetrics] = createSignal<MachineLoadReading | null | undefined>(undefined);

  createEffect(
    () => (props.online ? props.serverId : null),
    (serverId) => {
      setMetrics(serverId === null ? null : undefined);
      if (serverId === null) return;
      let current = true;
      const show = (next: MachineLoadReading | null) => {
        if (current) setMetrics(next);
      };
      window.codebot.storage.getMachineLoad(serverId).then(show, () => show(null));
      return () => {
        current = false;
      };
    },
  );

  const loadText = () => {
    const current = metrics();
    if (current === undefined) return t("server.settings.machinePickReading");
    const cpu = current?.cpuPercent ?? null;
    const memory = current ? memoryUsedPercent(current) : null;
    if (!current || cpu === null || memory === null) return t("server.settings.machinePickNoLoad");
    const gpu = current.gpuPercent;
    return gpu === null
      ? t("server.settings.machinePickLoad", { cpu, memory })
      : t("server.settings.machinePickLoadGpu", { cpu, memory, gpu });
  };

  return (
    <SettingsSection title={t("server.settings.machinePickTitle")}>
      <ItemGroup class="settings-modal-card">
        <Item>
          <ItemContent>
            <ItemTitle id="server-settings-machine-pick-label">{t("server.settings.machinePick")}</ItemTitle>
            <ItemDescription>{t("server.settings.machinePickDescription")}</ItemDescription>
            <ItemDescription>{loadText()}</ItemDescription>
          </ItemContent>
          <ItemActions>
            <Select<MachinePreference>
              class="settings-modal-select"
              options={[...MACHINE_PREFERENCES]}
              value={machinePreference(props.serverId)}
              placement="bottom-end"
              onChange={(next) => {
                if (next !== null) setMachinePreference(props.serverId, next);
              }}
              itemComponent={(item) => (
                <SelectItem item={item.item}>{t(PREFERENCE_LABEL[item.item.rawValue])}</SelectItem>
              )}
            >
              <SelectTrigger size="sm" aria-labelledby="server-settings-machine-pick-label">
                <SelectValue<MachinePreference>>
                  {(state) => t(PREFERENCE_LABEL[state.selectedOption() ?? "normal"])}
                </SelectValue>
              </SelectTrigger>
              <SelectContent mount={props.menuMount} />
            </Select>
          </ItemActions>
        </Item>
      </ItemGroup>
    </SettingsSection>
  );
}
