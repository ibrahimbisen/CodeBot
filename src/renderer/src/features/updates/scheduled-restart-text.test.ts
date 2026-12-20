import { createFormat, translateFor } from "@codebot/i18n";
import { scheduledRestartText } from "@codebot/ui/features/updates/restart-reasons";
import { describe, expect, it } from "vitest";

const text = { t: translateFor("en"), list: createFormat("en", null).list };

describe("scheduledRestartText", () => {
  it("names the work that a restart when idle waits for", () => {
    expect(scheduledRestartText({ mode: "when-idle", waitingFor: ["drain-task", "agent-turn"] }, text)).toBe(
      "CodeBot restarts when the agents are idle. Waiting for background agent work and an agent turn.",
    );
  });

  it("has only the plain text when it waits for nothing or restarts at once", () => {
    expect(scheduledRestartText({ mode: "when-idle", waitingFor: [] }, text)).toBe(
      "CodeBot restarts when the agents are idle.",
    );
    expect(scheduledRestartText({ mode: "now", waitingFor: ["agent-turn"] }, text)).toBe(
      "CodeBot restarts when the update is downloaded.",
    );
  });
});
