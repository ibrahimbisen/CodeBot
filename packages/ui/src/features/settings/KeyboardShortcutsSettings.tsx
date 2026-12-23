import {
  Button,
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemTitle,
  SettingsSection,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createSignal, createUniqueId, For, onCleanup, Show } from "solid-js";
import { TalkKeyCaps } from "../conversation/TalkKeyCaps";
import { isModifierCode, type TalkKey, talkKeyOfEvent } from "../conversation/talk-key";
import {
  defaultShortcut,
  FIXED_SHORTCUT_TITLES,
  type FixedShortcut,
  fixedShortcutChords,
  fixedShortcuts,
  isSameBinding,
  resolveShortcut,
  SHORTCUT_COMMANDS,
  SHORTCUT_DESCRIPTIONS,
  SHORTCUT_TITLES,
  type ShortcutChord,
  type ShortcutCommand,
  type ShortcutEnvironment,
  type ShortcutOverrides,
  type ShortcutRefusal,
  shortcutCodeOfEvent,
  shortcutCommands,
  shortcutRefusal,
  shortcutText,
} from "./keyboard-shortcuts";

export interface KeyboardShortcutsSettingsProps {
  environment: ShortcutEnvironment;
  overrides: ShortcutOverrides;
  onChange: (command: ShortcutCommand, key: ShortcutChord | null) => void;
  onResetAll: () => void;
}

interface ShortcutRowProps {
  command: ShortcutCommand;
  environment: ShortcutEnvironment;
  overrides: ShortcutOverrides;
  onChange: (key: ShortcutChord | null) => void;
}

function hasNoModifier(event: KeyboardEvent): boolean {
  return !event.ctrlKey && !event.altKey && !event.shiftKey && !event.metaKey;
}

function heldModifiers(event: KeyboardEvent): TalkKey | null {
  if (hasNoModifier(event)) return null;
  return { ctrl: event.ctrlKey, alt: event.altKey, shift: event.shiftKey, meta: event.metaKey, code: null };
}

function ShortcutRow(props: ShortcutRowProps): JSX.Element {
  const { t } = useText();
  const [recording, setRecording] = createSignal(false);
  const [pressed, setPressed] = createSignal<TalkKey | null>(null);
  const [refusal, setRefusal] = createSignal<ShortcutRefusal | null>(null);
  let recorder!: HTMLDivElement;
  const keysId = `keyboard-shortcut-keys-${createUniqueId()}`;
  const title = () => t(SHORTCUT_TITLES[props.command]);
  const current = () => resolveShortcut(props.command, props.overrides, props.environment);
  const isDefault = () => isSameBinding(current(), defaultShortcut(props.command, props.environment));
  const description = () => SHORTCUT_DESCRIPTIONS[props.command];
  const currentText = () => {
    const key = current();
    return key ? shortcutText(key, props.environment.platform, t) : t("shortcut.command.off");
  };
  const refusedState = () => (refusal() === null ? undefined : "true");
  const recordingState = () => (recording() ? "true" : "false");

  const refusalText = (value: ShortcutRefusal): string => {
    if (value.kind === "invalid") return t("settings.shortcuts.refused.invalid");
    if (value.kind === "reserved") return t("settings.shortcuts.refused.reserved");
    return t("settings.shortcuts.refused.taken", { command: t(SHORTCUT_TITLES[value.command]) });
  };

  const swallow = (event: KeyboardEvent) => {
    event.preventDefault();
    event.stopImmediatePropagation();
  };
  const down = (event: KeyboardEvent) => {
    swallow(event);
    if (event.code === "Escape" && hasNoModifier(event)) {
      stop();
      return;
    }
    if (event.repeat) return;
    if (isModifierCode(event.code)) {
      setRefusal(null);
      setPressed(heldModifiers(event));
      return;
    }
    const chord: ShortcutChord = { ...talkKeyOfEvent(event), code: shortcutCodeOfEvent(event) };
    const refused = shortcutRefusal(props.command, chord, props.overrides, props.environment);
    if (refused) {
      setPressed(chord);
      setRefusal(refused);
      return;
    }
    stop();
    if (isSameBinding(chord, current())) return;
    props.onChange(isSameBinding(chord, defaultShortcut(props.command, props.environment)) ? null : chord);
  };
  const up = (event: KeyboardEvent) => {
    swallow(event);
    if (refusal() === null) setPressed(heldModifiers(event));
  };
  const pressOutside = (event: PointerEvent) => {
    if (!(event.target instanceof Node && recorder.contains(event.target))) stop();
  };

  const reset = () => {
    const fallback = defaultShortcut(props.command, props.environment);
    const refused = fallback && shortcutRefusal(props.command, fallback, props.overrides, props.environment);
    if (refused) setRefusal(refused);
    else props.onChange(null);
  };

  function start(): void {
    if (recording()) return;
    setPressed(null);
    setRefusal(null);
    setRecording(true);
    window.addEventListener("keydown", down, true);
    window.addEventListener("keyup", up, true);
    window.addEventListener("blur", stop);
    window.addEventListener("pointerdown", pressOutside, true);
  }

  function stop(): void {
    if (!recording()) return;
    setRecording(false);
    setPressed(null);
    setRefusal(null);
    window.removeEventListener("keydown", down, true);
    window.removeEventListener("keyup", up, true);
    window.removeEventListener("blur", stop);
    window.removeEventListener("pointerdown", pressOutside, true);
  }

  onCleanup(stop);

  return (
    <Item data-settings-row={SHORTCUT_TITLES[props.command]} class="settings-modal-row">
      <ItemContent>
        <ItemTitle>{title()}</ItemTitle>
        <Show when={description()}>{(key) => <ItemDescription>{t(key())}</ItemDescription>}</Show>
        <Show when={refusal()}>
          {(value) => (
            <ItemDescription class="keyboard-shortcut-refusal" role="alert">
              {refusalText(value())}
            </ItemDescription>
          )}
        </Show>
      </ItemContent>
      <ItemActions>
        <div class="keyboard-shortcut-recorder" ref={recorder}>
          <span id={keysId} class="sr-only">
            {currentText()}
          </span>
          <Show when={!isDefault() && !recording()}>
            <Button variant="ghost" size="sm" type="button" onClick={reset}>
              {t("settings.shortcuts.reset")}
            </Button>
          </Show>
          <Button
            variant="ghost"
            size="sm"
            type="button"
            class="keyboard-shortcut-button"
            aria-label={t("settings.shortcuts.change", { command: title() })}
            aria-describedby={keysId}
            aria-pressed={recordingState()}
            data-refused={refusedState()}
            onClick={start}
            onBlur={stop}
          >
            <Show
              when={recording()}
              fallback={
                <Show
                  when={current()}
                  fallback={<span class="keyboard-shortcut-prompt">{t("shortcut.command.off")}</span>}
                >
                  {(key) => (
                    <TalkKeyCaps
                      binding={{ key: key(), platform: props.environment.platform }}
                      class="keyboard-shortcut-caps"
                    />
                  )}
                </Show>
              }
            >
              <Show
                when={pressed()}
                fallback={<span class="keyboard-shortcut-prompt">{t("settings.shortcuts.recording")}</span>}
              >
                {(key) => (
                  <TalkKeyCaps
                    binding={{ key: key(), platform: props.environment.platform }}
                    class="keyboard-shortcut-caps"
                  />
                )}
              </Show>
            </Show>
          </Button>
        </div>
      </ItemActions>
    </Item>
  );
}

function FixedShortcutCaps(props: { fixed: FixedShortcut; environment: ShortcutEnvironment }): JSX.Element {
  const chords = () => fixedShortcutChords(props.fixed, props.environment);
  const separator = () => (props.fixed === "switchServer" ? "–" : " ");
  return (
    <span class="keyboard-shortcut-fixed">
      <For each={chords()}>
        {(key, index) => (
          <>
            <Show when={index() > 0}>
              <span class="keyboard-shortcut-separator" aria-hidden="true">
                {separator()}
              </span>
            </Show>
            <TalkKeyCaps binding={{ key, platform: props.environment.platform }} class="keyboard-shortcut-caps" />
          </>
        )}
      </For>
    </span>
  );
}

export function KeyboardShortcutsSettings(props: KeyboardShortcutsSettingsProps): JSX.Element {
  const { t } = useText();
  const changed = () => SHORTCUT_COMMANDS.some((command) => props.overrides[command] !== undefined);

  return (
    <>
      <SettingsSection
        title={t("settings.shortcuts.section")}
        actions={
          <Show when={changed()}>
            <Button variant="ghost" size="sm" type="button" onClick={() => props.onResetAll()}>
              {t("settings.shortcuts.resetAll")}
            </Button>
          </Show>
        }
      >
        <ItemGroup class="settings-modal-card">
          <For each={shortcutCommands(props.environment)}>
            {(command) => (
              <ShortcutRow
                command={command}
                environment={props.environment}
                overrides={props.overrides}
                onChange={(key) => props.onChange(command, key)}
              />
            )}
          </For>
        </ItemGroup>
      </SettingsSection>

      <SettingsSection title={t("settings.shortcuts.fixed.section")}>
        <ItemGroup class="settings-modal-card">
          <For each={fixedShortcuts(props.environment)}>
            {(fixed) => (
              <Item data-settings-row={FIXED_SHORTCUT_TITLES[fixed]} class="settings-modal-row">
                <ItemContent>
                  <ItemTitle>{t(FIXED_SHORTCUT_TITLES[fixed])}</ItemTitle>
                </ItemContent>
                <ItemActions>
                  <FixedShortcutCaps fixed={fixed} environment={props.environment} />
                </ItemActions>
              </Item>
            )}
          </For>
        </ItemGroup>
      </SettingsSection>
    </>
  );
}
