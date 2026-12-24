import type { ServerAttentionChat } from "@codebot/contracts/ipc";
import { Button, UsersRound } from "@codebot/ui";
import { For, Show } from "solid-js";
import { useText } from "../../text";
import { AgentAvatar } from "../agents/AgentAvatar";
import { needsDarkText, SERVER_CARD_CHAT_LIMIT, type ServerAttentionView, serverBadgeText } from "./server-attention";

export function serverAttentionStyle(color: string | null): Record<string, string> {
  if (!color) return {};
  return {
    "--server-attention-color": color,
    "--server-attention-digits": needsDarkText(color)
      ? "var(--codebot-color-picker-dark)"
      : "var(--codebot-color-picker-light)",
  };
}

export function ServerAttentionMarks(props: { view: ServerAttentionView; round: boolean }) {
  const ringShown = () => props.view.chats.length > 0 || props.view.working;
  const turning = () => props.view.chats.length === 0 && props.view.working;
  return (
    <>
      <Show when={ringShown()}>
        <svg
          class={[
            "server-attention-ring",
            { "server-attention-ring-working": turning(), "server-attention-ring-muted": props.view.muted },
          ]}
          viewBox="0 0 36 36"
          fill="none"
          aria-hidden="true"
        >
          <rect class="server-attention-ring-line" x="1" y="1" width="34" height="34" rx={props.round ? 17 : 12} />
          <Show when={turning()}>
            <rect
              class="server-attention-ring-arc"
              x="1"
              y="1"
              width="34"
              height="34"
              rx={props.round ? 17 : 12}
              pathLength="100"
            />
          </Show>
        </svg>
      </Show>
      <Show when={serverBadgeText(props.view)}>
        {(text) => (
          <span
            class={["server-attention-badge", { "server-attention-badge-waiting": props.view.waiting > 0 }]}
            aria-hidden="true"
          >
            <Show when={props.view.waiting > 0}>
              <span class="server-attention-badge-question">?</span>
            </Show>
            {text()}
          </span>
        )}
      </Show>
    </>
  );
}

export function ServerAttentionCard(props: {
  name: string;
  view: ServerAttentionView;
  onOpenChat: (chat: ServerAttentionChat) => void;
}) {
  const { t } = useText();
  const shown = () => props.view.chats.slice(0, SERVER_CARD_CHAT_LIMIT);
  const hidden = () => props.view.chats.length - shown().length;
  function moveFocus(event: KeyboardEvent & { currentTarget: HTMLUListElement }): void {
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    const items = [...event.currentTarget.querySelectorAll("button")];
    const index = items.findIndex((item) => item === event.target);
    const next = items[(index + (event.key === "ArrowDown" ? 1 : items.length - 1)) % items.length];
    event.preventDefault();
    next?.focus();
  }
  return (
    <>
      <p class="server-attention-card-title">
        {`${props.name}: `}
        <Show when={props.view.unread > 0}>{t("server.rail.newAnswers", { count: props.view.unread })}</Show>
        <Show when={props.view.unread > 0 && props.view.waiting > 0}>{", "}</Show>
        <Show when={props.view.waiting > 0}>
          <span class="server-attention-waiting">{t("server.rail.needsYou", { count: props.view.waiting })}</span>
        </Show>
      </p>
      <ul class="server-attention-card-list" onKeyDown={moveFocus}>
        <For each={shown()} keyed={(chat) => `${chat.kind}:${chat.id}`}>
          {(chat) => (
            <li>
              <Button variant="ghost" class="server-attention-chat" onClick={() => props.onOpenChat(chat())}>
                <span class="server-attention-chat-face" aria-hidden="true">
                  <Show when={chat().kind === "agent"} fallback={<UsersRound class="size-4" />}>
                    <AgentAvatar agent={chatProfile(chat())} />
                  </Show>
                </span>
                <span class="server-attention-chat-text">
                  <span class="server-attention-chat-name">{chat().name}</span>
                  <span class={["server-attention-chat-state", { "server-attention-waiting": chat().waiting }]}>
                    {t(chat().waiting ? "server.rail.waitsForAnswer" : "server.rail.newAnswer")}
                  </span>
                </span>
              </Button>
            </li>
          )}
        </For>
      </ul>
      <Show when={hidden() > 0}>
        <p class="server-attention-card-more">{t("server.rail.more", { count: hidden() })}</p>
      </Show>
    </>
  );
}

function chatProfile(chat: ServerAttentionChat) {
  return {
    avatarSeed: chat.avatarSeed ?? chat.id,
    avatarHue: chat.avatarHue ?? null,
    avatarColor: chat.avatarColor ?? null,
    avatarUrl: chat.avatarUrl ?? null,
  };
}
