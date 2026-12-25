import { toAgentProfile } from "@codebot/ui/features/agents/agent-profile";
import { sidebarMessageLine } from "@codebot/ui/features/sidebar/sidebar-attention";
import { describe, expect, it } from "vitest";
import { STORY_AGENT_SUMMARIES } from "../../preview/fixtures";

const key = "sk-test-1234567890abcdef";

describe("the message line of a sidebar row", () => {
  it("hides a key and leaves out code and tool names", () => {
    const line = sidebarMessageLine(
      `The key is ${key}.\n\n\`\`\`sh\nrm -rf build\n\`\`\`\n\nI used mcp__codebot__send_message.`,
    );
    expect(line).not.toContain(key);
    expect(line).not.toContain("rm -rf");
    expect(line).not.toContain("mcp__");
    expect(line).toContain("The key is");
  });

  it("hides a key in the preview of an agent", () => {
    const [summary] = STORY_AGENT_SUMMARIES;
    if (!summary) throw new Error("There is no agent fixture.");
    expect(toAgentProfile({ ...summary, preview: `Use ${key} now.` }).preview).not.toContain(key);
  });
});
