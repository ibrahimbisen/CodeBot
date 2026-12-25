import {
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemTitle,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createSignal, onCleanup } from "solid-js";
import { listMicrophones, type MicrophoneChoice, savedMicrophone, saveMicrophone } from "../conversation/microphone";

const SYSTEM_CHOICE = "";

export function MicrophoneRow(props: { mount: HTMLElement | undefined }) {
  const { t } = useText();
  const [devices, setDevices] = createSignal<MicrophoneChoice[]>([]);
  const [chosen, setChosen] = createSignal(savedMicrophone());
  let disposed = false;
  let asked = false;

  async function refresh(): Promise<void> {
    const found = await listMicrophones().catch(() => []);
    if (!disposed) setDevices(found);
  }

  async function askForNames(): Promise<void> {
    if (asked || devices().some((device) => device.label !== "")) return;
    asked = true;
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true, video: false });
      await refresh();
      for (const track of stream.getTracks()) track.stop();
    } catch {
      asked = false;
    }
  }

  const changed = () => void refresh();
  navigator.mediaDevices?.addEventListener?.("devicechange", changed);
  onCleanup(() => {
    disposed = true;
    navigator.mediaDevices?.removeEventListener?.("devicechange", changed);
  });
  void refresh();

  const connected = (choice: MicrophoneChoice) =>
    devices().find((device) => device.deviceId === choice.deviceId) ??
    devices().find((device) => device.label !== "" && device.label === choice.label);
  const value = () => {
    const choice = chosen();
    return choice ? (connected(choice)?.deviceId ?? choice.deviceId) : SYSTEM_CHOICE;
  };
  const options = () => {
    const ids = [SYSTEM_CHOICE, ...devices().map((device) => device.deviceId)];
    return ids.includes(value()) ? ids : [...ids, value()];
  };
  const name = (deviceId: string) => {
    if (deviceId === SYSTEM_CHOICE) return t("settings.voice.microphone.system");
    const device = devices().find((candidate) => candidate.deviceId === deviceId);
    if (device) return device.label || t("composer.voice.microphone.unnamed");
    return t("settings.voice.microphone.disconnected", { name: chosen()?.label ?? "" });
  };

  function choose(deviceId: string): void {
    const device = devices().find((candidate) => candidate.deviceId === deviceId);
    if (deviceId !== SYSTEM_CHOICE && !device) return;
    saveMicrophone(device ?? null);
    setChosen(device ?? null);
  }

  return (
    <Item data-settings-row="settings.voice.microphone.title" class="settings-modal-row">
      <ItemContent>
        <ItemTitle>{t("settings.voice.microphone.title")}</ItemTitle>
        <ItemDescription>{t("settings.voice.microphone.description")}</ItemDescription>
      </ItemContent>
      <ItemActions>
        <Select<string>
          class="settings-modal-select"
          options={options()}
          value={value()}
          onChange={(next) => next !== null && next !== value() && choose(next)}
          onOpenChange={(open) => open && void askForNames()}
          placement="bottom-end"
          itemComponent={(selectProps) => (
            <SelectItem item={selectProps.item}>{name(selectProps.item.rawValue)}</SelectItem>
          )}
        >
          <SelectTrigger size="sm" aria-label={t("settings.voice.microphone.title")}>
            <SelectValue<string>>{(state) => name(state.selectedOption())}</SelectValue>
          </SelectTrigger>
          <SelectContent mount={props.mount} />
        </Select>
      </ItemActions>
    </Item>
  );
}
