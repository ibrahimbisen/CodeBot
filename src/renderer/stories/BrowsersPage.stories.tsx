import type { BrowserTab } from "@codebot/contracts/ipc";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { BrowsersPageView, type BrowsersPageViewProps } from "../src/features/browser/BrowsersPageView";
import { storySiteIcon } from "./story-site-icon";

const now = Date.now();
const agents: Record<string, string> = { "agent-research": "Research", "agent-mail": "Mail helper" };

const tab = (id: string, title: string, url: string, agentId: string | null, usedSecondsAgo: number): BrowserTab => ({
  id,
  title,
  url,
  loading: false,
  ownerThreadId: agentId === null ? null : `${agentId}-thread`,
  ownerAgentId: agentId,
  lastUsedAt: now - usedSecondsAgo * 1_000,
});

const tabs: BrowserTab[] = [
  {
    ...tab("tab-news", "Example News - Top stories", "https://news.example.com/top", "agent-research", 12),
    icon: storySiteIcon("N", "crimson"),
    shown: true,
  },
  {
    ...tab("tab-docs", "Project plan - Docs", "https://docs.example.com/d/plan", "agent-research", 45),
    icon: storySiteIcon("D", "royalblue"),
  },
  { ...tab("tab-mail", "Inbox (3) - Webmail", "https://mail.example.com/inbox", "agent-mail", 300), sleeping: true },
  {
    ...tab("tab-shop", "Order status", "https://shop.example.com/orders", "agent-mail", 20),
    userOpened: true,
  },
];

function Preview(props: Partial<BrowsersPageViewProps>) {
  return (
    <div style={{ height: "100vh", display: "flex", "flex-direction": "column" }}>
      <BrowsersPageView
        tabs={props.tabs ?? tabs}
        enabled={props.enabled ?? true}
        limit={props.limit === undefined ? 3 : props.limit}
        now={now}
        closing={new Set()}
        canTurnOn={props.canTurnOn ?? true}
        turningOn={false}
        agentName={(item) => (item.ownerAgentId === null ? undefined : agents[item.ownerAgentId])}
        onBack={fn()}
        onView={fn()}
        onClose={fn()}
        onTurnOn={fn()}
      />
    </div>
  );
}

const meta = {
  title: "Browser/Browsers page",
  component: Preview,
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof Preview>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {};
export const Empty: Story = { args: { tabs: [] } };
export const Off: Story = { args: { enabled: false } };
export const OffMember: Story = { args: { enabled: false, canTurnOn: false } };
