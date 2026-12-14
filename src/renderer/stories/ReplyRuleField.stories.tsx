import { DEFAULT_REPLY_RULE, DEFAULT_WORKING_STYLE, PROJECT_LIMITS, WORKING_STYLE_LIMIT } from "@codebot/contracts/ipc";
import { Item, ItemContent, ItemDescription, ItemGroup, ItemTitle, SettingsSection, Switch } from "@codebot/ui";
import { ReplyRuleField } from "@codebot/ui/features/settings/ReplyRuleField";
import { createSignal } from "solid-js";
import type { Meta, StoryObj } from "storybook-solidjs-vite";

function ConversationRows() {
  const [rule, setRule] = createSignal<string | null>(null);
  const [style, setStyle] = createSignal<string | null>(null);
  return (
    <div class="settings-modal-page" style={{ width: "720px", padding: "24px" }}>
      <SettingsSection title="Conversations">
        <ItemGroup class="settings-modal-card">
          <Item class="settings-modal-row">
            <ItemContent>
              <ItemTitle>Send with Enter</ItemTitle>
              <ItemDescription>Press Shift+Enter for a new line.</ItemDescription>
            </ItemContent>
            <Switch checked />
          </Item>
          <Item class="settings-modal-row reply-rule-row">
            <ItemContent>
              <ReplyRuleField
                title="Reply rule"
                description="Every chat gets this rule. Projects can use their own rule."
                value={rule()}
                defaultRule={DEFAULT_REPLY_RULE}
                maxLength={PROJECT_LIMITS.replyRule}
                onSave={setRule}
              />
            </ItemContent>
          </Item>
          <Item class="settings-modal-row reply-rule-row">
            <ItemContent>
              <ReplyRuleField
                title="Working style"
                description="How agents work in their chats. Agents get it in their main chat and in threads that you open. It starts on."
                value={style()}
                defaultRule={DEFAULT_WORKING_STYLE}
                maxLength={WORKING_STYLE_LIMIT}
                rows={10}
                onSave={setStyle}
              />
            </ItemContent>
          </Item>
        </ItemGroup>
      </SettingsSection>
    </div>
  );
}

const meta = {
  title: "Settings/Reply rule field",
  component: ConversationRows,
} satisfies Meta<typeof ConversationRows>;

export default meta;

export const Collapsed: StoryObj<typeof meta> = {};
