import type { CodeBotDesktopApi, TerminalData } from "@codebot/contracts/ipc";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { TerminalPanel } from "../src/features/terminal/TerminalPanel";
import { openTerminalTab, splitTerminal, terminalScope } from "../src/features/terminal/terminal-sessions";
import { createMockTerminal } from "../src/preview/mock-terminal";
import { createMockCodeBot } from "./mock-codebot";

const ESC = "\u001b[";
const DEMO = [
  `${ESC}2mLast login: Mon Dec 14 09:41:07 on ttys004${ESC}0m`,
  `${ESC}1;35m~/code/codebot${ESC}0m ${ESC}36mmain${ESC}0m ${ESC}32m❯${ESC}0m git status --short`,
  ` ${ESC}32mM${ESC}0m src/renderer/src/features/terminal/terminal.css`,
  ` ${ESC}31mD${ESC}0m src/renderer/src/old-panel.tsx`,
  `${ESC}33m??${ESC}0m src/renderer/stories/TerminalPanel.stories.tsx`,
  `${ESC}1;35m~/code/codebot${ESC}0m ${ESC}36mmain${ESC}0m ${ESC}32m❯${ESC}0m bun run typecheck`,
  `${ESC}34minfo${ESC}0m  checking 2,418 files`,
  `${ESC}33mwarn${ESC}0m  1 unused export in ${ESC}4msrc/legacy.ts${ESC}0m`,
  `${ESC}32m✓${ESC}0m done in ${ESC}1m4.2s${ESC}0m`,
  [0, 1, 2, 3, 4, 5, 6, 7].map((code) => `${ESC}4${code}m  ${ESC}0m`).join("") +
    "  " +
    [0, 1, 2, 3, 4, 5, 6, 7].map((code) => `${ESC}10${code}m  ${ESC}0m`).join(""),
  `${ESC}1;35m~/code/codebot${ESC}0m ${ESC}36mmain${ESC}0m ${ESC}32m❯${ESC}0m `,
].join("\r\n");

function demoTerminal(): CodeBotDesktopApi["terminal"] {
  const base = createMockTerminal();
  const listeners = new Set<(event: TerminalData) => void>();
  return {
    ...base,
    open: async (input) => {
      const session = await base.open(input);
      setTimeout(() => {
        for (const listener of listeners) listener({ id: session.id, data: `\r\n${DEMO}` });
      }, 30);
      return session;
    },
    onData: (listener) => {
      listeners.add(listener);
      const stop = base.onData(listener);
      return () => {
        listeners.delete(listener);
        stop();
      };
    },
  };
}

function installFakePort(): void {
  const mock = createMockCodeBot();
  window.codebot = { ...mock.api, terminal: demoTerminal() };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

async function openStoryTerminals(scope: string, split: boolean): Promise<void> {
  installFakePort();
  if (terminalScope(scope)) return;
  openTerminalTab(scope, null);
  await settle();
  openTerminalTab(scope, null);
  await settle();
  if (split) splitTerminal(scope, null);
  await settle();
}

function TerminalStory(props: { scope: string }) {
  return (
    <div class="conversation-panel" style={{ height: "100vh", display: "flex", "flex-direction": "column" }}>
      <div style={{ flex: "1 1 auto" }} />
      <div class="composer-wrap">
        <div class="composer" style={{ "min-height": "96px" }} />
      </div>
      <TerminalPanel scope={props.scope} cwd={null} />
    </div>
  );
}

const meta = {
  title: "Conversation/TerminalPanel",
  parameters: { layout: "fullscreen", a11y: { test: "off" } },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  beforeEach: () => openStoryTerminals("story-default", false),
  render: () => <TerminalStory scope="story-default" />,
};

export const Split: Story = {
  beforeEach: () => openStoryTerminals("story-split", true),
  render: () => <TerminalStory scope="story-split" />,
};
