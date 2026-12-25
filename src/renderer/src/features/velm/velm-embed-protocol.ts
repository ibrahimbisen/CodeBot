import type { AppLanguage } from "@codebot/contracts/app-language";
import {
  type DynamicRecord,
  isBoolean,
  isDynamicRecord,
  isNumber,
  isOneOf,
  isString,
} from "@codebot/contracts/runtime-values";
import { VELM_STAGE_ENTRY, velmStagePath } from "./velm-stage";

const VELM_EMBED_PROTOCOL = 1;

const MAX_BOARD_ID = 1_024;
const MAX_TITLE = 1_000;
const MAX_MESSAGE = 2_000;
const MAX_URL = 8_192;
const MAX_TABS = 10_000;
const MAX_FLUSH_ID = 128;
const MAX_FILE_ID = 128;
const MAX_EXTENSION = 10;
const SAVE_FALLBACK_NAME = "Velm export";
const REFUSED_NAME_CHARACTERS = '/\\:*?"<>|';
const DEVICE_NAME = /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/iu;
const MIME_TYPE = /^[a-z0-9][a-z0-9!#$&^_.+-]{0,62}\/[a-z0-9][a-z0-9!#$&^_.+-]{0,62}$/u;
const MAX_LOCALE = 64;
const MAX_SETTING_ROWS = 32;
const MAX_SETTING_LABEL = 200;
const MAX_SETTING_DESCRIPTION = 1_000;
const MAX_SETTING_SECTION = 100;
const MAX_REVISION = 256;
const LOCALE_TAG = /^[A-Za-z]{2,8}(?:[-_.@][A-Za-z0-9]+)*$/u;

const VELM_SAVE_NAME_LIMIT = 200;
const VELM_SAVE_ERROR_LIMIT = 300;
export const VELM_SAVE_BYTES_LIMIT = 512 * 1024 * 1024;

export type VelmThemeMode = "dark" | "light";

export type VelmClock = "12" | "24";

export const VELM_THEME_COLOR_NAMES = [
  "canvas",
  "surface",
  "raised",
  "border",
  "text",
  "muted",
  "accent",
  "accentText",
  "onAccent",
  "danger",
] as const;

export type VelmThemeColorName = (typeof VELM_THEME_COLOR_NAMES)[number];

export type VelmThemeColors = Readonly<Partial<Record<VelmThemeColorName, string>>>;

export interface VelmTheme {
  readonly mode: VelmThemeMode;
  readonly colors: VelmThemeColors;
  readonly font: string | null;
  readonly clock?: VelmClock | null;
  readonly locale?: string | null;
}

export interface VelmConnection {
  readonly apiBase: string;
  readonly token: string;
}

export interface VelmBoard {
  readonly id: string;
  readonly title: string;
}

export interface VelmFileToSave {
  readonly name: string;
  readonly mime: string;
  readonly bytes: ArrayBuffer;
}

export type VelmSaveOutcome = { readonly saved: true } | { readonly saved: false; readonly error?: string };

const VELM_SETTING_KEYS = ["align_objects", "snap_to_grid", "link_previews", "minimap", "wheel_zooms"] as const;

export type VelmSettingKey = (typeof VELM_SETTING_KEYS)[number];

interface VelmSettingRow {
  readonly key: VelmSettingKey;
  readonly section: string;
  readonly label: string;
  readonly description: string;
  readonly fallback: boolean;
}

export interface VelmSettings {
  readonly rows: readonly VelmSettingRow[];
  readonly values: Readonly<Partial<Record<VelmSettingKey, boolean>>>;
  readonly revision: string;
  readonly error: string | null;
}

const VELM_HOST_COMMANDS = [
  "CommandPalette",
  "PresentationMode",
  "KeyboardShortcuts",
  "Documentation",
  "About",
  "ImportFromMiro",
] as const;

export type VelmHostCommand = (typeof VELM_HOST_COMMANDS)[number];

export interface VelmHostOffers {
  readonly files?: boolean;
  readonly settings?: boolean;
}

const VELM_FRAME_ERROR_CODES = [
  "init-timeout",
  "unauthorized",
  "api-unreachable",
  "no-webgpu",
  "gpu-unavailable",
  "board-missing",
  "bad-board",
  "internal",
] as const;

export type VelmFrameErrorCode = (typeof VELM_FRAME_ERROR_CODES)[number];

const FATAL_BY_DEFAULT: ReadonlySet<VelmFrameErrorCode> = new Set(["init-timeout", "unauthorized", "api-unreachable"]);

type VelmFrameMessage =
  | { readonly type: "hello"; readonly supported: boolean }
  | { readonly type: "ready" }
  | { readonly type: "state"; readonly board: VelmBoard | null; readonly tabs: number; readonly unsaved: boolean }
  | {
      readonly type: "error";
      readonly code: VelmFrameErrorCode;
      readonly message: string | null;
      readonly fatal: boolean;
    }
  | { readonly type: "flushed"; readonly id: string; readonly unsaved: boolean }
  | { readonly type: "open-link"; readonly url: string }
  | { readonly type: "save-file"; readonly id: string; readonly file: VelmFileToSave | null }
  | { readonly type: "presentation"; readonly active: boolean }
  | { readonly type: "settings"; readonly settings: VelmSettings }
  | { readonly type: "open-settings" };

interface VelmThemeFields {
  readonly theme: VelmThemeMode;
  readonly colors: VelmThemeColors;
  readonly font?: string;
  readonly clock?: VelmClock;
  readonly locale?: string;
}

interface VelmEnvelope {
  readonly protocol: typeof VELM_EMBED_PROTOCOL;
}

export type VelmHostMessage = VelmEnvelope &
  (
    | ({
        readonly type: "velm:init";
        readonly token: string;
        readonly apiBase: string;
        readonly files?: "host";
        readonly settings?: "host";
      } & VelmThemeFields)
    | ({ readonly type: "velm:set-theme" } & VelmThemeFields)
    | { readonly type: "velm:open-board"; readonly id: string }
    | { readonly type: "velm:visibility"; readonly visible: boolean }
    | { readonly type: "velm:flush"; readonly id: string }
    | { readonly type: "velm:file-saved"; readonly id: string; readonly saved: boolean; readonly error?: string }
    | { readonly type: "velm:end-presentation" }
    | { readonly type: "velm:get-settings" }
    | { readonly type: "velm:set-setting"; readonly key: VelmSettingKey; readonly value: boolean }
    | { readonly type: "velm:run-command"; readonly id: VelmHostCommand }
  );

function boundedText(value: unknown, limit: number): string | null {
  return isString(value) && value.length > 0 && value.length <= limit ? value : null;
}

function webUrl(value: unknown): string | null {
  const text = boundedText(value, MAX_URL);
  if (text === null) return null;
  try {
    const url = new URL(text);
    return url.protocol === "https:" || url.protocol === "http:" ? url.href : null;
  } catch {
    return null;
  }
}

function boardOf(value: unknown): VelmBoard | null | undefined {
  if (value === null || value === undefined) return null;
  if (!isDynamicRecord(value)) return undefined;
  const id = boundedText(value.id, MAX_BOARD_ID);
  if (id === null) return undefined;
  return { id, title: isString(value.title) ? value.title.slice(0, MAX_TITLE) : "" };
}

function tabCount(value: unknown): number {
  return Array.isArray(value) ? Math.min(value.length, MAX_TABS) : 0;
}

function withoutLoneHighSurrogate(text: string): string {
  const last = text.charCodeAt(text.length - 1);
  return last >= 0xd800 && last <= 0xdbff ? text.slice(0, -1) : text;
}

function trimName(text: string): string {
  return text
    .trim()
    .replace(/^[. ]+/u, "")
    .replace(/[. ]+$/u, "");
}

function isUnsafeNameCharacter(character: string): boolean {
  const code = character.charCodeAt(0);
  return code < 0x20 || (code >= 0x7f && code <= 0x9f) || REFUSED_NAME_CHARACTERS.includes(character);
}

function spacedName(text: string): string {
  return Array.from(text, (character) => (isUnsafeNameCharacter(character) ? " " : character))
    .join("")
    .replace(/\s+/gu, " ");
}

export function velmSaveName(value: unknown): string {
  let name = trimName(spacedName(isString(value) ? value : ""));
  if (DEVICE_NAME.test(name)) name = `Velm ${name}`;
  if (name.length > VELM_SAVE_NAME_LIMIT) {
    const dot = name.lastIndexOf(".");
    const extension = dot > 0 && name.length - dot <= MAX_EXTENSION ? name.slice(dot) : "";
    const stem = withoutLoneHighSurrogate(name.slice(0, VELM_SAVE_NAME_LIMIT - extension.length));
    name = trimName(`${trimName(stem)}${extension}`);
  }
  return name || SAVE_FALLBACK_NAME;
}

export function velmSaveMime(value: unknown): string {
  const bare = isString(value) ? (value.split(";")[0] ?? "").trim().toLowerCase() : "";
  return MIME_TYPE.test(bare) ? bare : "application/octet-stream";
}

function fileOf(data: DynamicRecord): VelmFileToSave | null {
  const bytes = data.bytes;
  if (!(bytes instanceof ArrayBuffer) || bytes.byteLength > VELM_SAVE_BYTES_LIMIT) return null;
  return { name: velmSaveName(data.name), mime: velmSaveMime(data.mime), bytes };
}

function settingRowOf(value: unknown): VelmSettingRow | null {
  if (!isDynamicRecord(value) || value.type !== "boolean" || !isOneOf(VELM_SETTING_KEYS, value.key)) return null;
  const label = boundedText(value.label, MAX_SETTING_LABEL);
  if (label === null) return null;
  return {
    key: value.key,
    section: boundedText(value.section, MAX_SETTING_SECTION) ?? "",
    label,
    description: boundedText(value.description, MAX_SETTING_DESCRIPTION) ?? "",
    fallback: value.default === true,
  };
}

function settingsOf(data: DynamicRecord): VelmSettings | null {
  if (!Array.isArray(data.schema) || !isDynamicRecord(data.values) || !isString(data.revision)) return null;
  if (data.revision.length > MAX_REVISION) return null;
  const rows: VelmSettingRow[] = [];
  for (const value of data.schema.slice(0, MAX_SETTING_ROWS)) {
    const row = settingRowOf(value);
    if (row && !rows.some((known) => known.key === row.key)) rows.push(row);
  }
  const values: Partial<Record<VelmSettingKey, boolean>> = {};
  for (const key of VELM_SETTING_KEYS) {
    const value = data.values[key];
    if (isBoolean(value)) values[key] = value;
  }
  const error = isString(data.error) ? oneLine(data.error, VELM_SAVE_ERROR_LIMIT) : "";
  return { rows, values, revision: data.revision, error: error || null };
}

function errorOf(data: DynamicRecord): VelmFrameMessage {
  const code = isOneOf(VELM_FRAME_ERROR_CODES, data.code) ? data.code : "internal";
  return {
    type: "error",
    code,
    message: boundedText(data.message, MAX_MESSAGE),
    fatal: isBoolean(data.fatal) ? data.fatal : FATAL_BY_DEFAULT.has(code),
  };
}

export function readVelmFrameMessage(data: unknown): VelmFrameMessage | null {
  if (!isDynamicRecord(data) || !isString(data.type)) return null;
  if (data.type === "velm:hello") {
    if (data.protocol === VELM_EMBED_PROTOCOL) return { type: "hello", supported: true };
    return isNumber(data.protocol) ? { type: "hello", supported: false } : null;
  }
  if (data.protocol !== VELM_EMBED_PROTOCOL) return null;
  switch (data.type) {
    case "velm:ready":
      return { type: "ready" };
    case "velm:state": {
      const board = boardOf(data.board);
      if (board === undefined) return null;
      return { type: "state", board, tabs: tabCount(data.tabs), unsaved: data.unsaved === true };
    }
    case "velm:error":
      return errorOf(data);
    case "velm:flushed": {
      const id = boundedText(data.id, MAX_FLUSH_ID);
      return id === null ? null : { type: "flushed", id, unsaved: data.unsaved !== false };
    }
    case "velm:open-link": {
      const url = webUrl(data.url);
      return url === null ? null : { type: "open-link", url };
    }
    case "velm:save-file": {
      const id = boundedText(data.id, MAX_FILE_ID);
      return id === null ? null : { type: "save-file", id, file: fileOf(data) };
    }
    case "velm:presentation":
      return isBoolean(data.active) ? { type: "presentation", active: data.active } : null;
    case "velm:settings": {
      const settings = settingsOf(data);
      return settings === null ? null : { type: "settings", settings };
    }
    case "velm:open-settings":
      return data.section === "velm" ? { type: "open-settings" } : null;
    default:
      return null;
  }
}

export function velmEmbedOrigin(location: Pick<Location, "origin">): string | null {
  return location.origin && location.origin !== "null" ? location.origin : null;
}

export function isVelmFrameEvent(
  event: Pick<MessageEvent, "origin" | "source">,
  frame: Window | null,
  origin: string,
): boolean {
  return frame !== null && event.source === frame && event.origin === origin;
}

export function velmFrameUrl(base: string, board: string | null): string {
  const url = new URL(velmStagePath(VELM_STAGE_ENTRY), base);
  url.searchParams.set("embed", "1");
  if (board !== null) url.searchParams.set("board", board);
  return url.href;
}

function canonicalLocale(tag: string): string | null {
  try {
    return Intl.getCanonicalLocales(tag)[0] ?? null;
  } catch {
    return null;
  }
}

export function velmLocale(language: AppLanguage, systemLocale: string): string | null {
  if (language === "system") return null;
  const system = canonicalLocale(systemLocale);
  return system !== null && system.split("-")[0]?.toLowerCase() === language ? system : language;
}

function localeOf(value: string | null | undefined): string | null {
  return value && value.length <= MAX_LOCALE && LOCALE_TAG.test(value) ? value : null;
}

function themeFields(theme: VelmTheme): VelmThemeFields {
  const locale = localeOf(theme.locale);
  return {
    theme: theme.mode,
    colors: theme.colors,
    ...(theme.font === null ? {} : { font: theme.font }),
    ...(theme.clock === "12" || theme.clock === "24" ? { clock: theme.clock } : {}),
    ...(locale === null ? {} : { locale }),
  };
}

export function velmInitMessage(
  connection: VelmConnection,
  theme: VelmTheme,
  offers: VelmHostOffers = {},
): VelmHostMessage {
  return {
    type: "velm:init",
    protocol: VELM_EMBED_PROTOCOL,
    token: connection.token,
    apiBase: connection.apiBase,
    ...themeFields(theme),
    ...(offers.files ? { files: "host" as const } : {}),
    ...(offers.settings ? { settings: "host" as const } : {}),
  };
}

export function velmThemeMessage(theme: VelmTheme): VelmHostMessage {
  return { type: "velm:set-theme", protocol: VELM_EMBED_PROTOCOL, ...themeFields(theme) };
}

export function velmOpenBoardMessage(id: string): VelmHostMessage {
  return { type: "velm:open-board", protocol: VELM_EMBED_PROTOCOL, id };
}

export function velmVisibilityMessage(visible: boolean): VelmHostMessage {
  return { type: "velm:visibility", protocol: VELM_EMBED_PROTOCOL, visible };
}

export function velmFlushMessage(id: string): VelmHostMessage {
  return { type: "velm:flush", protocol: VELM_EMBED_PROTOCOL, id };
}

export function velmEndPresentationMessage(): VelmHostMessage {
  return { type: "velm:end-presentation", protocol: VELM_EMBED_PROTOCOL };
}

export function velmGetSettingsMessage(): VelmHostMessage {
  return { type: "velm:get-settings", protocol: VELM_EMBED_PROTOCOL };
}

export function velmSetSettingMessage(key: VelmSettingKey, value: boolean): VelmHostMessage {
  return { type: "velm:set-setting", protocol: VELM_EMBED_PROTOCOL, key, value };
}

export function velmRunCommandMessage(id: VelmHostCommand): VelmHostMessage {
  return { type: "velm:run-command", protocol: VELM_EMBED_PROTOCOL, id };
}

function oneLine(text: string, limit: number): string {
  return withoutLoneHighSurrogate(text.replace(/\s+/gu, " ").trim().slice(0, limit)).trimEnd();
}

export function velmFileSavedMessage(id: string, outcome: VelmSaveOutcome): VelmHostMessage {
  const error = outcome.saved ? "" : oneLine(outcome.error ?? "", VELM_SAVE_ERROR_LIMIT);
  return {
    type: "velm:file-saved",
    protocol: VELM_EMBED_PROTOCOL,
    id,
    saved: outcome.saved,
    ...(error ? { error } : {}),
  };
}
