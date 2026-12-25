import type { AppTextKey } from "@codebot/i18n";
import { ChevronRight, DropdownMenu } from "@codebot/ui";
import { For, Show } from "solid-js";
import { useText } from "../../text";
import { MenuMark } from "../sidebar/SidebarFilterMenu";
import {
  REMOTE_STREAM_FRAME_RATE_TEXT,
  REMOTE_STREAM_FRAME_RATES,
  REMOTE_STREAM_QUALITIES,
  REMOTE_STREAM_QUALITY_TEXT,
  REMOTE_STREAM_RESOLUTION_TEXT,
  REMOTE_STREAM_RESOLUTIONS,
  type RemoteStreamChoiceField,
  type RemoteStreamSettings,
  type RemoteStreamTextKey,
} from "./remote-stream-settings";

export interface RemoteViewerInputMenu {
  macShortcuts: boolean;
  relativeMouse: boolean;
  relativeMouseOn: boolean;
  keys: boolean;
  secureAttention: boolean;
}

export type RemoteViewerCommand = { type: "pointer-lock" } | { type: "key"; key: string };

interface RemoteStreamMenuProps {
  settings: RemoteStreamSettings;
  onChange: (settings: RemoteStreamSettings) => void;
  input?: RemoteViewerInputMenu | undefined;
  onViewerCommand?: ((command: RemoteViewerCommand) => void) | undefined;
  /** Where the submenus open. The remote desktop layer lies over document.body, so pass it here. */
  mount?: HTMLElement | undefined;
}

const SEND_KEYS = [
  { key: "Delete", text: "remoteDesktop.stream.key.delete" },
  { key: "Insert", text: "remoteDesktop.stream.key.insert" },
  { key: "PrintScreen", text: "remoteDesktop.stream.key.printScreen" },
] as const satisfies readonly { key: string; text: AppTextKey }[];
const FUNCTION_KEYS = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12] as const;

function SendKeyMenu(props: {
  input: RemoteViewerInputMenu;
  onViewerCommand: (command: RemoteViewerCommand) => void;
  mount?: HTMLElement | undefined;
}) {
  const { t } = useText();
  const press = (key: string) => props.onViewerCommand({ type: "key", key });
  return (
    <DropdownMenu.Sub overlap gutter={4}>
      <DropdownMenu.SubTrigger>
        <span>{t("remoteDesktop.stream.sendKey")}</span>
        <ChevronRight size={14} aria-hidden="true" />
      </DropdownMenu.SubTrigger>
      <DropdownMenu.Portal mount={props.mount ?? document.body}>
        <DropdownMenu.SubContent class="ui-action-menu" aria-label={t("remoteDesktop.stream.sendKey")}>
          <DropdownMenu.Item onSelect={() => press("windows")}>
            <span>{t("remoteDesktop.stream.key.windows")}</span>
          </DropdownMenu.Item>
          <Show when={props.input.secureAttention}>
            <DropdownMenu.Item onSelect={() => press("secure-attention")}>
              <span>{t("remoteDesktop.stream.key.secureAttention")}</span>
            </DropdownMenu.Item>
          </Show>
          <For each={SEND_KEYS}>
            {(entry) => (
              <DropdownMenu.Item onSelect={() => press(entry.key)}>
                <span>{t(entry.text)}</span>
              </DropdownMenu.Item>
            )}
          </For>
          <For each={FUNCTION_KEYS}>
            {(number) => (
              <DropdownMenu.Item onSelect={() => press(`F${number}`)}>
                <span>{t("remoteDesktop.stream.key.function", { number: String(number) })}</span>
              </DropdownMenu.Item>
            )}
          </For>
        </DropdownMenu.SubContent>
      </DropdownMenu.Portal>
    </DropdownMenu.Sub>
  );
}

const STREAM_CHOICE_TITLE = {
  quality: "remoteDesktop.stream.quality",
  resolution: "remoteDesktop.stream.resolution",
  frameRate: "remoteDesktop.stream.frameRate",
} as const satisfies Record<RemoteStreamChoiceField, AppTextKey>;

function StreamChoice<K extends RemoteStreamChoiceField>(props: {
  field: K;
  options: readonly RemoteStreamSettings[K][];
  labels: Record<RemoteStreamSettings[K], RemoteStreamTextKey>;
  menu: RemoteStreamMenuProps;
}) {
  const { t } = useText();
  const label = (value: RemoteStreamSettings[K]): RemoteStreamTextKey => props.labels[value];
  const title = (): (typeof STREAM_CHOICE_TITLE)[RemoteStreamChoiceField] => STREAM_CHOICE_TITLE[props.field];
  return (
    <DropdownMenu.Sub overlap gutter={4}>
      <DropdownMenu.SubTrigger>
        <span>{t(title())}</span>
        <span class="ui-menu-trailing">{t(label(props.menu.settings[props.field]))}</span>
        <ChevronRight size={14} aria-hidden="true" />
      </DropdownMenu.SubTrigger>
      <DropdownMenu.Portal mount={props.menu.mount ?? document.body}>
        <DropdownMenu.SubContent class="ui-action-menu" aria-label={t(title())}>
          <DropdownMenu.RadioGroup
            value={props.menu.settings[props.field]}
            onChange={(value: string) => {
              const choice = props.options.find((option) => option === value);
              if (choice !== undefined && choice !== props.menu.settings[props.field])
                props.menu.onChange({ ...props.menu.settings, [props.field]: choice });
            }}
          >
            <For each={props.options}>
              {(option) => (
                <DropdownMenu.RadioItem value={option}>
                  <MenuMark on={props.menu.settings[props.field] === option} />
                  <span>{t(label(option))}</span>
                  <Show when={option === "ultra"}>
                    <span class="ui-menu-trailing">{t("remoteDesktop.stream.quality.ultraHint")}</span>
                  </Show>
                </DropdownMenu.RadioItem>
              )}
            </For>
          </DropdownMenu.RadioGroup>
        </DropdownMenu.SubContent>
      </DropdownMenu.Portal>
    </DropdownMenu.Sub>
  );
}

export function RemoteStreamMenuItems(props: RemoteStreamMenuProps) {
  const { t } = useText();
  return (
    <>
      <StreamChoice
        field="quality"
        options={REMOTE_STREAM_QUALITIES}
        labels={REMOTE_STREAM_QUALITY_TEXT}
        menu={props}
      />
      <StreamChoice
        field="resolution"
        options={REMOTE_STREAM_RESOLUTIONS}
        labels={REMOTE_STREAM_RESOLUTION_TEXT}
        menu={props}
      />
      <StreamChoice
        field="frameRate"
        options={REMOTE_STREAM_FRAME_RATES}
        labels={REMOTE_STREAM_FRAME_RATE_TEXT}
        menu={props}
      />
      <DropdownMenu.CheckboxItem
        checked={props.settings.stats}
        closeOnSelect={false}
        onChange={() => props.onChange({ ...props.settings, stats: !props.settings.stats })}
      >
        <MenuMark on={props.settings.stats} />
        <span>{t("remoteDesktop.stream.stats")}</span>
      </DropdownMenu.CheckboxItem>
      <Show when={props.input}>
        {(input) => (
          <>
            <DropdownMenu.CheckboxItem
              checked={props.settings.actualSize}
              onChange={() => props.onChange({ ...props.settings, actualSize: !props.settings.actualSize })}
            >
              <MenuMark on={props.settings.actualSize} />
              <span>{t("remoteDesktop.stream.actualSize")}</span>
            </DropdownMenu.CheckboxItem>
            <Show when={input().macShortcuts}>
              <DropdownMenu.CheckboxItem
                checked={props.settings.macShortcuts}
                closeOnSelect={false}
                onChange={() => props.onChange({ ...props.settings, macShortcuts: !props.settings.macShortcuts })}
              >
                <MenuMark on={props.settings.macShortcuts} />
                <span>{t("remoteDesktop.stream.macShortcuts")}</span>
              </DropdownMenu.CheckboxItem>
            </Show>
            <Show when={input().relativeMouse && props.onViewerCommand}>
              <DropdownMenu.CheckboxItem
                checked={input().relativeMouseOn}
                onChange={() => props.onViewerCommand?.({ type: "pointer-lock" })}
              >
                <MenuMark on={input().relativeMouseOn} />
                <span>{t("remoteDesktop.stream.relativeMouse")}</span>
              </DropdownMenu.CheckboxItem>
            </Show>
            <Show when={input().keys ? props.onViewerCommand : undefined}>
              {(command) => <SendKeyMenu input={input()} onViewerCommand={command()} mount={props.mount} />}
            </Show>
          </>
        )}
      </Show>
    </>
  );
}
