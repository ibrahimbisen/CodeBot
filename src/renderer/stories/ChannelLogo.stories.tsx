import { AgentAvatar } from "@codebot/ui/features/agents/AgentAvatar";
import { ChannelAvatar } from "@codebot/ui/features/channels/ChannelAvatar";
import { For } from "solid-js";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { STORY_AGENTS } from "./fixtures";

const meta = {
  title: "Channels/ChannelLogo",
  parameters: { layout: "fullscreen", a11y: { test: "todo" } },
} satisfies Meta;
export default meta;

const PHOTO = `data:image/svg+xml,${encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" fill="#e8b88a"/><circle cx="32" cy="26" r="12" fill="#6b4226"/><ellipse cx="32" cy="62" rx="24" ry="20" fill="#2f5d8a"/><circle cx="32" cy="29" r="10" fill="#f3d2b0"/></svg>',
)}`;

const PROFILES = [
  { memberId: "member-alice", name: "Alice Chen", avatarUrl: PHOTO },
  { memberId: "member-maya", name: "Maya Singh" },
  { memberId: "member-tom", name: "Tom Lee" },
  { memberId: "member-sara", name: "Sara Kovacs" },
  { memberId: "member-ben", name: "Ben Ortiz" },
];

const [chief, research, sales] = STORY_AGENTS;
const NO_PEOPLE: string[] = [];
const CASES = [
  { id: "c-one", name: "Code review", label: "1 agent", agents: [chief], people: NO_PEOPLE },
  { id: "c-two", name: "Monthly budget", label: "2 agents", agents: [chief, research], people: NO_PEOPLE },
  { id: "c-three", name: "Launch plan", label: "3 agents", agents: [chief, research, sales], people: NO_PEOPLE },
  {
    id: "c-mixed",
    name: "Weekend trip",
    label: "2 people (1 photo) + 2 agents",
    agents: [chief, research],
    people: ["member-alice", "member-maya"],
  },
  {
    id: "c-many",
    name: "Zorp club",
    label: "7 members",
    agents: [chief, research, sales],
    people: PROFILES.slice(0, 4).map((profile) => profile.memberId),
  },
];

function Logo(props: { item: (typeof CASES)[number]; size: number }) {
  return (
    <span style={{ "--channel-avatar-size": `${props.size}px`, display: "inline-flex" }}>
      <ChannelAvatar
        channelId={props.item.id}
        name={props.item.name}
        members={props.item.agents.flatMap((agent) => (agent ? [{ agentId: agent.id }] : []))}
        people={props.item.people.map((memberId) => ({ memberId }))}
        profiles={PROFILES}
        agents={STORY_AGENTS}
        layout="cluster"
      />
    </span>
  );
}

function Row(props: { item: (typeof CASES)[number] }) {
  return (
    <div style={{ display: "flex", gap: "28px", "align-items": "center" }}>
      <strong style={{ width: "150px", color: "var(--codebot-text-muted)" }}>{props.item.label}</strong>
      <Logo item={props.item} size={96} />
      <Logo item={props.item} size={56} />
      <span style={{ display: "inline-flex", gap: "10px", "align-items": "center", width: "190px" }}>
        <Logo item={props.item} size={32} />
        <strong>{props.item.name}</strong>
        <Logo item={props.item} size={20} />
      </span>
      <div class="sidebar" style={{ width: "320px", position: "relative", height: "auto", padding: "0 10px" }}>
        <div class="agent-list" style={{ display: "grid", gap: "2px" }}>
          <div class="agent-row" style={{ display: "flex", gap: "10px", padding: "4px 8px", "align-items": "center" }}>
            <span class="agent-row-avatar">
              <Logo item={props.item} size={36} />
            </span>
            <span class="agent-row-copy">
              <strong>{props.item.name}</strong>
            </span>
          </div>
          <div class="agent-row" style={{ display: "flex", gap: "10px", padding: "4px 8px", "align-items": "center" }}>
            <span class="agent-row-avatar">
              <span style={{ display: "inline-flex", width: "36px", height: "36px" }}>
                <AgentAvatar agent={research} seed={research?.avatarSeed ?? "research"} />
              </span>
            </span>
            <span class="agent-row-copy">
              <strong>Research</strong>
            </span>
          </div>
        </div>
      </div>
    </div>
  );
}

export const Members: StoryObj = {
  render: () => (
    <div
      style={{
        display: "grid",
        gap: "26px",
        padding: "28px",
        width: "1100px",
        background: "var(--codebot-bg-canvas)",
        color: "var(--codebot-text-primary)",
      }}
    >
      <For each={CASES}>{(item) => <Row item={item} />}</For>
    </div>
  ),
};
