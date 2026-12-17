import type {
  DynamicIslandAttentionEntry,
  DynamicIslandPresentation,
  DynamicIslandServer,
} from "@codebot/contracts/ipc";
import type { AppFormat, AppTranslate } from "@codebot/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";
import { useText } from "../../text";
import { ServerLogo } from "../servers/ServerLogo";

export interface IslandServerLabel extends DynamicIslandServer {
  shortName: string;
  compactName: string;
}

export interface IslandServerLabels {
  forRequest: (serverId: string) => IslandServerLabel | undefined;
  forWork: (serverId: string) => IslandServerLabel | undefined;
}

const SHORT_NAME_LENGTH = 20;
const COMPACT_NAME_LENGTH = 10;
const DIFFERENCE_LEAD = 2;
const WAITING_SERVERS_SHOWN = 3;
const WAITING_NAMES_LENGTH = 36;

export function islandServerLabels(presentation: DynamicIslandPresentation): IslandServerLabels {
  const names = presentation.serverNames;
  const servers = names?.servers ?? [];
  const shortNames = shortServerNames(servers, SHORT_NAME_LENGTH);
  const compactNames = shortServerNames(servers, COMPACT_NAME_LENGTH);
  const labels = new Map(
    servers.map((server, index) => [
      server.id,
      {
        ...server,
        shortName: shortNames[index] ?? server.name,
        compactName: compactNames[index] ?? server.name,
      },
    ]),
  );
  return {
    forRequest: (serverId) => labels.get(serverId),
    forWork: (serverId) => (names?.show === "all" ? labels.get(serverId) : undefined),
  };
}

function shortServerNames(servers: readonly DynamicIslandServer[], length: number): string[] {
  const cut = servers.map((server) => cutMiddle(server.name, length));
  return servers.map((server, index) => {
    const twin = servers.find((_, at) => at !== index && cut[at] === cut[index]);
    return twin ? cutAroundDifference(server.name, twin.name, length) : (cut[index] ?? server.name);
  });
}

function cutMiddle(name: string, length: number): string {
  const characters = Array.from(name);
  if (characters.length <= length) return name;
  const tail = Math.floor((length - 1) / 2);
  const head = length - 1 - tail;
  return `${characters.slice(0, head).join("").trimEnd()}…${characters.slice(-tail).join("").trimStart()}`;
}

function cutAroundDifference(name: string, other: string, length: number): string {
  const characters = Array.from(name);
  const others = Array.from(other);
  const difference = characters.findIndex((character, index) => character !== others[index]);
  const start = Math.max(1, Math.min(difference - DIFFERENCE_LEAD, characters.length - length + 1));
  const shown = characters.slice(start, start + length - 1);
  const rest = start + shown.length < characters.length;
  return `…${(rest ? shown.slice(0, -1) : shown).join("").trim()}${rest ? "…" : ""}`;
}

export function islandRequest(
  presentation: DynamicIslandPresentation,
): Pick<DynamicIslandAttentionEntry, "serverId" | "item"> | undefined {
  const first = presentation.board?.attention[0];
  if (first) return first;
  if (presentation.mode === "idle" || presentation.mode === "working" || presentation.mode === "message")
    return undefined;
  return { serverId: presentation.serverId, item: presentation.item };
}

export function islandLabelWithServers(
  label: string,
  presentation: DynamicIslandPresentation,
  t: AppTranslate,
  format: AppFormat,
): string {
  const request = islandRequest(presentation);
  if (!request) return label;
  const labels = islandServerLabels(presentation);
  const serverIds = new Set([
    request.serverId,
    ...(presentation.board?.attention ?? []).map((entry) => entry.serverId),
  ]);
  const names = [...serverIds].flatMap((serverId) => labels.forRequest(serverId)?.name ?? []);
  if (names.length === 0) return label;
  return t("island.label.onServers", { label, count: names.length, servers: format.list(names) });
}

export function IslandServerTag(props: { server: IslandServerLabel }): JSX.Element {
  const { t } = useText();
  return (
    <span
      class="island-server"
      role="img"
      aria-label={t("island.server.label", { name: props.server.name })}
      title={props.server.name}
    >
      <ServerLogo serverId={props.server.id} url={props.server.logoUrl} appearance={props.server.appearance} />
      <span class="island-server-name">{props.server.shortName}</span>
    </span>
  );
}

export function IslandServersWaiting(props: { servers: readonly IslandServerLabel[] }): JSX.Element {
  const { t } = useText();
  const shown = () => props.servers.slice(0, WAITING_SERVERS_SHOWN);
  const roomy = () =>
    shown().reduce((length, server) => length + Array.from(server.shortName).length, 0) <= WAITING_NAMES_LENGTH;
  const hidden = () => props.servers.length - shown().length;
  return (
    <span class="island-server-waiting" aria-hidden="true">
      <For each={shown()} keyed={(server) => server.id}>
        {(server) => (
          <span class="island-server">
            <ServerLogo serverId={server().id} url={server().logoUrl} appearance={server().appearance} />
            <span class="island-server-name">{roomy() ? server().shortName : server().compactName}</span>
          </span>
        )}
      </For>
      <Show when={hidden() > 0}>
        <span class="island-board-heading-count">{t("island.board.more", { number: hidden() })}</span>
      </Show>
    </span>
  );
}
