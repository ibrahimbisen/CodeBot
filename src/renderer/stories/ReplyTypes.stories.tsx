import type { ConversationUiBlock } from "@codebot/contracts/ui-blocks";
import type { AgentMessage } from "@codebot/ui/data";
import { HtmlBrowserOpener } from "@codebot/ui/features/conversation/html-browser-opener";
import { createSignal, onCleanup } from "solid-js";
import { fn } from "storybook/test";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { createConversationController } from "../src/features/conversation/Conversation";
import { ConversationView } from "../src/features/conversation/ConversationView";
import { ConversationControllerProvider } from "../src/features/conversation/conversation-controller-context";
import { CONVERSATION_STORY_ARGS, StoryAppProviders, storyConversationApi } from "./conversation-story-support";
import { createMockCodeBot } from "./mock-codebot";
import {
  LIVE_PAGE_HTML,
  PENDING_API_KEY_BLOCK,
  PENDING_CONFIRM_BLOCK,
  PENDING_QUESTIONS_PROMPT,
  REPLY_TYPES_AGENT_ID,
  REPLY_TYPES_PINNED,
  replyTypesMessages,
  STREAMING_STAGES,
  streamingConversation,
  uiBlockPrompt,
} from "./reply-types-fixtures";

type ConversationArgs = Parameters<typeof ConversationView>[0];

function ReplyTypesConversation(props: {
  messages: AgentMessage[];
  activeTurnId?: string | null;
  prompt?: ConversationArgs["prompt"];
  promptUiBlock?: ConversationUiBlock;
}) {
  const previousApi = window.codebot;
  const mock = createMockCodeBot({ pinnedMessages: { [REPLY_TYPES_AGENT_ID]: REPLY_TYPES_PINNED } });
  const controller = createConversationController({ onTypingChange: CONVERSATION_STORY_ARGS.onTypingChange });
  window.codebot = Object.assign(storyConversationApi(mock.api), { visualPage: async () => LIVE_PAGE_HTML });
  onCleanup(() => {
    mock.dispose();
    window.codebot = previousApi;
  });
  return (
    <HtmlBrowserOpener open={fn()}>
      <div class="conversation-story-frame">
        <StoryAppProviders>
          <ConversationControllerProvider controller={controller}>
            <ConversationView
              {...CONVERSATION_STORY_ARGS}
              appSettingOpener={() => fn()}
              messages={props.messages}
              activeTurnId={props.activeTurnId ?? null}
              prompt={props.prompt}
              {...(props.promptUiBlock ? { promptUiBlock: props.promptUiBlock } : {})}
            />
          </ConversationControllerProvider>
        </StoryAppProviders>
      </div>
    </HtmlBrowserOpener>
  );
}

function StreamingReplyConversation(props: { stage?: number }) {
  const [stage, setStage] = createSignal(props.stage ?? 0);
  const messages = () => replyTypesMessages(streamingConversation(STREAMING_STAGES[stage()] ?? ""));
  if (props.stage === undefined) {
    const timer = window.setInterval(() => setStage((current) => (current + 1) % STREAMING_STAGES.length), 1_200);
    onCleanup(() => window.clearInterval(timer));
  }
  return <ReplyTypesStreamingView messages={messages} />;
}

function ReplyTypesStreamingView(props: { messages: () => AgentMessage[] }) {
  const previousApi = window.codebot;
  const mock = createMockCodeBot();
  const controller = createConversationController({ onTypingChange: CONVERSATION_STORY_ARGS.onTypingChange });
  window.codebot = storyConversationApi(mock.api);
  onCleanup(() => {
    mock.dispose();
    window.codebot = previousApi;
  });
  return (
    <HtmlBrowserOpener open={fn()}>
      <div class="conversation-story-frame">
        <StoryAppProviders>
          <ConversationControllerProvider controller={controller}>
            <ConversationView {...CONVERSATION_STORY_ARGS} messages={props.messages()} activeTurnId="rt-turn-stream" />
          </ConversationControllerProvider>
        </StoryAppProviders>
      </div>
    </HtmlBrowserOpener>
  );
}

interface ReplyTypesArgs {
  stage?: number;
}

const meta = {
  title: "Conversation/Reply types",
  parameters: { layout: "fullscreen" },
} satisfies Meta<ReplyTypesArgs>;

export default meta;
type Story = StoryObj<ReplyTypesArgs>;

export const AllReplyTypes: Story = {
  name: "All reply types",
  render: () => <ReplyTypesConversation messages={replyTypesMessages()} />,
};

export const PendingConfirm: Story = {
  name: "Pending ask_ui confirm",
  render: () => (
    <ReplyTypesConversation
      messages={replyTypesMessages().slice(0, 3)}
      prompt={uiBlockPrompt(PENDING_CONFIRM_BLOCK)}
      promptUiBlock={PENDING_CONFIRM_BLOCK}
    />
  ),
};

export const PendingApiKey: Story = {
  name: "Pending API key request",
  render: () => (
    <ReplyTypesConversation
      messages={replyTypesMessages().slice(0, 3)}
      prompt={uiBlockPrompt(PENDING_API_KEY_BLOCK)}
      promptUiBlock={PENDING_API_KEY_BLOCK}
    />
  ),
};

export const PendingQuestions: Story = {
  name: "Pending AskUserQuestion",
  render: () => (
    <ReplyTypesConversation messages={replyTypesMessages().slice(0, 3)} prompt={PENDING_QUESTIONS_PROMPT} />
  ),
};

export const StreamingReply: Story = {
  name: "Streaming partial Markdown",
  render: () => <StreamingReplyConversation />,
};

export const StreamingStages: Story = {
  name: "Streaming stage (fixed)",
  args: { stage: 0 },
  render: (storyArgs) => <StreamingReplyConversation stage={storyArgs.stage ?? 0} />,
};
