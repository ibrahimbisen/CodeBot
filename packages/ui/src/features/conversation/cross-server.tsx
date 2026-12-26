import { serverPlushHex } from "@codebot/brand/bloub-avatar";
import type { ServerAppearance } from "@codebot/contracts/team-protocol/host-appearance-v1";
import { ArrowDownLeft, ArrowRight, ArrowUpRight, Button, ChevronDown } from "@codebot/ui";
import type { JSX } from "@solidjs/web";
import { Dynamic } from "@solidjs/web";
import { createContext, createEffect, createSignal, Show, useContext } from "solid-js";
import type { AgentMessageMarkerModel, AgentProfile } from "../../data";
import { useText } from "../../text";
import { AgentAvatar } from "../agents/AgentAvatar";
import { ServerLogo } from "../servers/ServerLogo";
import { formatChatTimestamp } from "./chat-timestamp";

/**
 * Design preview of the messages between agents on different servers. Without a provider nothing changes:
 * only the preview story sets one.
 */
export type CrossServerLook = "line" | "bubble" | "route";

export interface CrossServerServer {
  name: string;
  logoUrl: string | null;
  appearance?: ServerAppearance | null | undefined;
  online: boolean;
}

export interface CrossServerSettings {
  look: CrossServerLook;
  /** `undefined` for a server that was removed. */
  server: (serverId: string) => CrossServerServer | undefined;
}

const CrossServerContext = createContext<CrossServerSettings | null>(null);

export function CrossServerPreview(props: { settings: CrossServerSettings | null; children: JSX.Element }) {
  return <CrossServerContext value={props.settings}>{props.children}</CrossServerContext>;
}

export function useCrossServer(): CrossServerSettings | null {
  return useContext(CrossServerContext);
}

export function isCrossServerMarker(marker: AgentMessageMarkerModel): boolean {
  return marker.direction === "incoming"
    ? marker.sourceAgentId.includes("@")
    : marker.targetDeliveries.some((delivery) => delivery.agentId.includes("@"));
}

interface CrossServerMessageProps {
  marker: AgentMessageMarkerModel;
  agents: AgentProfile[];
  onSelectAgent: (agentId: string) => void;
  onToggle?: ((messageId: string) => void) | undefined;
  text?: ((messageId: string, bare?: boolean) => JSX.Element) | undefined;
}

export function CrossServerMessage(props: CrossServerMessageProps) {
  const settings = useCrossServer();
  const { t, format } = useText();
  const incoming = () => props.marker.direction === "incoming";
  const remoteIds = () =>
    (incoming() ? [props.marker.sourceAgentId] : props.marker.targetDeliveries.map((d) => d.agentId)).filter((id) =>
      id.includes("@"),
    );
  const remoteId = () => remoteIds()[0] ?? "";
  const serverId = () => remoteId().slice(remoteId().indexOf("@") + 1);
  const peer = () => props.marker.peers?.find((candidate) => candidate.id === remoteId());
  const server = () => settings?.server(serverId());
  const serverName = () => server()?.name ?? peer()?.server ?? serverId();
  const remoteName = () => {
    const name = peer()?.name ?? t("chat.marker.unavailableAgent");
    const more = remoteIds().length - 1;
    return more > 0 ? `${name} +${more}` : name;
  };
  const localAgent = () => {
    const id = incoming() ? props.marker.targetDeliveries[0]?.agentId : props.marker.sourceAgentId;
    return props.agents.find((agent) => agent.id === id);
  };
  const remoteAgent = () => props.agents.find((agent) => agent.id === remoteId());
  const state = () => {
    const current = server();
    if (!current) return t("chat.crossServer.removed");
    return current.online ? undefined : t("chat.crossServer.offline");
  };
  const color = () =>
    server() ? serverPlushHex(serverId(), server()?.appearance?.color) : "var(--codebot-text-muted)";
  const time = () => formatChatTimestamp(new Date(props.marker.timestamp), format);
  const style = () => `--cross-server-color: ${color()}`;
  const label = () =>
    `${t(incoming() ? "chat.crossServer.from" : "chat.crossServer.to")} ${t("chat.peer.agentOnServer", {
      agent: remoteName(),
      server: serverName(),
    })}`;

  const direction = () => (
    <span class="cross-server-direction">
      <Dynamic component={incoming() ? ArrowDownLeft : ArrowUpRight} aria-hidden="true" />
      {t(incoming() ? "chat.crossServer.from" : "chat.crossServer.to")}
    </span>
  );
  const logo = () => (
    <span class="cross-server-logo" data-removed={server() ? undefined : ""}>
      <ServerLogo serverId={serverId()} url={server()?.logoUrl ?? null} appearance={server()?.appearance} />
    </span>
  );
  // Offline and removed stay whole: only the name of the server is cut.
  const serverLabel = () => (
    <>
      <span class="cross-server-server">{serverName()}</span>
      <Show when={state()}>{(text) => <span class="cross-server-state">({text()})</span>}</Show>
    </>
  );
  const who = () => (
    <span class="cross-server-who" title={label()}>
      {logo()}
      <span class="cross-server-name">{remoteName()}</span>
      <span aria-hidden="true">·</span>
      {serverLabel()}
    </span>
  );
  const stamp = () => (
    <time class="cross-server-time" datetime={props.marker.timestamp}>
      {time()}
    </time>
  );
  const body = () => <div class="cross-server-body">{props.text?.(props.marker.messageId, true)}</div>;
  // The cards show the text without a press, so a long one is cut to a few lines.
  const foldedBody = () => <FoldedBody>{body()}</FoldedBody>;

  // The one-line look keeps the folded line of today: a press opens the text.
  const [openHere, setOpenHere] = createSignal(false);
  const open = () => props.marker.expanded === true || openHere();
  const toggle = () => {
    if (props.onToggle && props.marker.expanded !== undefined) props.onToggle(props.marker.messageId);
    else setOpenHere(!openHere());
  };

  const line = () => (
    <>
      <Button
        variant="ghost"
        type="button"
        class="cross-server-pill"
        aria-expanded={open() ? "true" : "false"}
        onClick={toggle}
      >
        {direction()}
        {who()}
        {stamp()}
        <ChevronDown class="cross-server-chevron" aria-hidden="true" />
      </Button>
      <Show when={open()}>
        <div class="cross-server-card">{body()}</div>
      </Show>
    </>
  );
  const bubble = () => (
    <div class="cross-server-card">
      <div class="cross-server-head">
        {direction()}
        {who()}
        {stamp()}
      </div>
      {foldedBody()}
    </div>
  );
  const end = (agent: AgentProfile | undefined, id: string, name: string, place: JSX.Element) => (
    <Button
      variant="ghost"
      type="button"
      class="cross-server-end"
      disabled={!agent}
      onClick={() => props.onSelectAgent(id)}
    >
      <AgentAvatar agent={agent} seed={id} />
      <span class="cross-server-end-text">
        <span class="cross-server-name">{name}</span>
        {place}
      </span>
    </Button>
  );
  const route = () => {
    const remote = () =>
      end(
        remoteAgent(),
        remoteId(),
        remoteName(),
        <span class="cross-server-place">
          {logo()}
          {serverLabel()}
        </span>,
      );
    const local = () =>
      end(
        localAgent(),
        localAgent()?.id ?? "",
        localAgent()?.name ?? t("chat.message.agentFallback"),
        <span class="cross-server-place">{t("chat.crossServer.thisComputer")}</span>,
      );
    return (
      <div class="cross-server-card">
        <div class="cross-server-head">
          <Show
            when={incoming()}
            fallback={
              <>
                {local()}
                <ArrowRight class="cross-server-arrow" aria-hidden="true" />
                {remote()}
              </>
            }
          >
            {remote()}
            <ArrowRight class="cross-server-arrow" aria-hidden="true" />
            {local()}
          </Show>
          <span class="cross-server-kind">
            {t(incoming() ? "chat.crossServer.received" : "chat.crossServer.sent")}
            {stamp()}
          </span>
        </div>
        {foldedBody()}
      </div>
    );
  };

  return (
    <section
      class="cross-server"
      aria-label={label()}
      data-look={settings?.look}
      data-direction={props.marker.direction}
      style={style()}
    >
      {settings?.look === "line" ? line() : settings?.look === "bubble" ? bubble() : route()}
    </section>
  );
}

function FoldedBody(props: { children: JSX.Element }) {
  const { t } = useText();
  const [box, setBox] = createSignal<HTMLDivElement>();
  const [open, setOpen] = createSignal(false);
  const [cut, setCut] = createSignal(false);
  createEffect(box, (element) => {
    const content = element?.firstElementChild;
    if (!element || !content) return;
    const observer = new ResizeObserver(() => {
      if (!element.hasAttribute("data-open")) setCut(element.scrollHeight > element.clientHeight + 2);
    });
    observer.observe(element);
    observer.observe(content);
    return () => observer.disconnect();
  });
  return (
    <>
      <div
        ref={setBox}
        class="cross-server-fold"
        data-open={open() ? "" : undefined}
        data-cut={cut() && !open() ? "" : undefined}
      >
        {props.children}
      </div>
      <Show when={cut()}>
        <Button
          variant="ghost"
          type="button"
          class="cross-server-more"
          aria-expanded={open() ? "true" : "false"}
          onClick={() => setOpen(!open())}
        >
          {t(open() ? "chat.message.showLess" : "chat.message.showFull")}
        </Button>
      </Show>
    </>
  );
}
