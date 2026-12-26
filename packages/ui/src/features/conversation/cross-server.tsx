import { serverPlushHex } from "@codebot/brand/bloub-avatar";
import type { ServerAppearance } from "@codebot/contracts/team-protocol/host-appearance-v1";
import { ArrowDownLeft, ArrowUpRight, Button, ChevronDown, CirclePause, Clock3, TriangleAlert } from "@codebot/ui";
import type { JSX } from "@solidjs/web";
import { Dynamic } from "@solidjs/web";
import { createContext, createSignal, createUniqueId, Show, useContext } from "solid-js";
import type { AgentMessageMarkerModel } from "../../data";
import { useText } from "../../text";
import { ServerLogo } from "../servers/ServerLogo";
import { formatChatTimestamp } from "./chat-timestamp";

/** What the app knows now about a server that an agent of a message runs on. */
export interface CrossServerServer {
  name: string | null;
  logoUrl: string | null;
  appearance?: ServerAppearance | null | undefined;
  state: "online" | "offline" | "removed";
}

/** `undefined`: the app knows nothing about this server. */
export type CrossServerDirectory = (serverId: string) => CrossServerServer | undefined;

const CrossServerContext = createContext<CrossServerDirectory>(() => undefined);

export function CrossServerProvider(props: { directory: CrossServerDirectory; children: JSX.Element }) {
  return <CrossServerContext value={(serverId) => props.directory(serverId)}>{props.children}</CrossServerContext>;
}

/**
 * The directory of a list of servers. `mayBeRemoved` is for chats of this computer: their other servers are all in
 * the list, so a missing one was removed. A chat of another computer can name a server that this list never had.
 */
export function crossServerDirectory(
  servers: readonly (CrossServerServer & { id: string })[],
  mayBeRemoved: boolean,
): CrossServerDirectory {
  return (serverId) =>
    servers.find((server) => server.id === serverId) ??
    (mayBeRemoved ? { name: null, logoUrl: null, state: "removed" } : undefined);
}

/** A message marker with an agent on another server than the agent of the chat: only its id has an `@`. */
export function isCrossServerMarker(marker: AgentMessageMarkerModel): boolean {
  return marker.direction === "incoming"
    ? marker.sourceAgentId.includes("@")
    : marker.targetDeliveries.some((delivery) => delivery.agentId.includes("@"));
}

/** What a sent message still has to say about its way to the other server. */
export function crossServerDelivery(marker: AgentMessageMarkerModel): "waiting" | "failed" | "stopped" | undefined {
  if (marker.direction !== "outgoing") return undefined;
  const statuses = marker.targetDeliveries
    .filter((delivery) => delivery.agentId.includes("@"))
    .map((delivery) => delivery.status);
  if (statuses.some((status) => status === "failed" || status === "interrupted")) return "failed";
  if (statuses.includes("cancelled")) return "stopped";
  return statuses.includes("queued") ? "waiting" : undefined;
}

const DELIVERY = {
  waiting: { icon: Clock3, text: "chat.crossServer.waiting" },
  failed: { icon: TriangleAlert, text: "chat.crossServer.notDelivered" },
  stopped: { icon: CirclePause, text: "chat.crossServer.stopped" },
} as const;

interface CrossServerMessageProps {
  marker: AgentMessageMarkerModel;
  agents: readonly { id: string; name: string }[];
  announce?: boolean | undefined;
  /** With `onToggle`, `marker.expanded` says if the text is open, and a marker without it has no text. */
  onToggle?: ((messageId: string) => void) | undefined;
  /** The text of the message inside `frame`, and after it what else today's opened message shows. */
  text?: ((messageId: string, frame: (body: JSX.Element) => JSX.Element) => JSX.Element) | undefined;
}

export function CrossServerMessage(props: CrossServerMessageProps) {
  const directory = useContext(CrossServerContext);
  const { t, format } = useText();
  const incoming = () => props.marker.direction === "incoming";
  const agentIds = () =>
    incoming() ? [props.marker.sourceAgentId] : props.marker.targetDeliveries.map((delivery) => delivery.agentId);
  const remoteId = () => agentIds().find((id) => id.includes("@")) ?? "";
  const serverId = () => remoteId().slice(remoteId().indexOf("@") + 1);
  const peer = (id: string) => props.marker.peers?.find((candidate) => candidate.id === id);
  const server = () => directory(serverId());
  const serverName = () => server()?.name || peer(remoteId())?.server || t("chat.crossServer.anotherServer");
  const agentName = (id: string) =>
    (id.includes("@") ? peer(id)?.name : props.agents.find((agent) => agent.id === id)?.name) ||
    t("chat.marker.unavailableAgent");
  const remoteName = () => agentName(remoteId());
  const more = () => agentIds().length - 1;
  const state = () => {
    const current = server()?.state;
    if (current === "removed") return t("chat.crossServer.removed");
    return current === "offline" ? t("chat.crossServer.offline") : undefined;
  };
  const delivery = () => {
    const current = crossServerDelivery(props.marker);
    return current && { kind: current, ...DELIVERY[current] };
  };
  const known = () => {
    const current = server();
    return current && current.state !== "removed" ? current : undefined;
  };
  const color = () => (known() ? serverPlushHex(serverId(), known()?.appearance?.color) : "var(--codebot-text-muted)");
  const direction = () => t(incoming() ? "chat.crossServer.from" : "chat.crossServer.to");
  const label = () => {
    const names =
      more() > 0
        ? agentIds()
            .map((id) => agentName(id))
            .join(", ")
        : remoteName();
    const parts = [`${direction()} ${t("chat.peer.agentOnServer", { agent: names, server: serverName() })}`, state()];
    const sent = delivery();
    if (sent) parts.push(t(sent.text));
    return parts.filter(Boolean).join(", ");
  };

  const [openHere, setOpenHere] = createSignal(false);
  const openable = () => props.text !== undefined && (!props.onToggle || props.marker.expanded !== undefined);
  const open = () => openable() && (props.onToggle ? props.marker.expanded === true : openHere());
  const toggle = () => {
    if (props.onToggle) props.onToggle(props.marker.messageId);
    else setOpenHere(!openHere());
  };
  const textId = createUniqueId();

  const face = () => (
    <>
      <span class="cross-server-direction">
        <Dynamic component={incoming() ? ArrowDownLeft : ArrowUpRight} aria-hidden="true" />
        {direction()}
      </span>
      <span class="cross-server-who">
        <span class="cross-server-logo" data-removed={known() ? undefined : ""}>
          <ServerLogo serverId={serverId()} url={known()?.logoUrl ?? null} appearance={known()?.appearance} />
        </span>
        <span class="cross-server-name">{remoteName()}</span>
        <Show when={more() > 0}>
          <span class="cross-server-state">+{more()}</span>
        </Show>
        <span aria-hidden="true">·</span>
        <span class="cross-server-server">{serverName()}</span>
        {/* Offline and removed stay whole: only the names are cut. */}
        <Show when={state()}>{(text) => <span class="cross-server-state">({text()})</span>}</Show>
      </span>
      <Show when={delivery()}>
        {(sent) => (
          <span class="cross-server-delivery" data-delivery={sent().kind}>
            <Dynamic component={sent().icon} aria-hidden="true" />
            {t(sent().text)}
          </span>
        )}
      </Show>
      <time class="cross-server-time" datetime={props.marker.timestamp}>
        {formatChatTimestamp(new Date(props.marker.timestamp), format)}
      </time>
    </>
  );

  return (
    // biome-ignore lint/a11y/useSemanticElements: a fieldset is for the controls of a form.
    <div
      class="cross-server"
      role="group"
      aria-live={props.announce ? "polite" : "off"}
      aria-label={label()}
      data-direction={props.marker.direction}
      style={`--cross-server-color: ${color()}`}
    >
      <Show
        when={openable()}
        fallback={
          <span class="cross-server-pill" title={label()}>
            {face()}
          </span>
        }
      >
        <Button
          variant="ghost"
          type="button"
          class="cross-server-pill"
          title={label()}
          aria-expanded={open() ? "true" : "false"}
          aria-controls={open() ? textId : undefined}
          data-cuelume-tap={open() ? "close" : "open"}
          onClick={toggle}
        >
          {face()}
          <ChevronDown class="cross-server-chevron" aria-hidden="true" />
        </Button>
      </Show>
      <Show when={open()}>
        <div class="cross-server-text" id={textId}>
          {props.text?.(props.marker.messageId, (body) => (
            <div class="cross-server-card">{body}</div>
          ))}
        </div>
      </Show>
    </div>
  );
}
