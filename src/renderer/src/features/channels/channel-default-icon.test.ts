import { defaultChannelIcon } from "@codebot/ui/features/channels/channel-default-icon";
import { describe, expect, it } from "vitest";

describe("defaultChannelIcon", () => {
  it("picks an icon from a word in the name", () => {
    expect(defaultChannelIcon("a", "Team code review").name).toBe("code");
    expect(defaultChannelIcon("a", "Monthly budget").name).toBe("card");
    expect(defaultChannelIcon("a", "Trip to Rome").name).toBe("globe");
    expect(defaultChannelIcon("a", "Inbox triage").name).toBe("mail");
  });

  it("uses the id when no word fits, and the result is stable", () => {
    const first = defaultChannelIcon("chat-17", "Zorp");
    expect(defaultChannelIcon("chat-17", "Quux")).toEqual(first);
    expect(defaultChannelIcon("chat-18", "Zorp").hue).toBeTypeOf("number");
  });
});
