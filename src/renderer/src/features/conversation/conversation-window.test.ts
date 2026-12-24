import { describe, expect, test } from "vitest";
import { windowedSnapshotMessages, windowModeOfPage } from "./conversation-merge";

const rows = (...ids: string[]) => ids.map((id) => ({ id }));

describe("the part of a chat that a jump to a message opens", () => {
  test("a part that reaches the newest message follows the chat", () => {
    expect(windowModeOfPage(rows("7", "8", "9"), "9")).toBe("latest");
  });

  test("a part in the middle stays apart from the newest messages", () => {
    expect(windowModeOfPage(rows("3", "4", "5"), "9")).toBe("around");
    expect(windowModeOfPage(rows("3", "4", "5"), undefined)).toBe("around");
  });

  test("a new message does not join a part in the middle", () => {
    const shown = windowedSnapshotMessages(rows("3", "4", "5"), rows("1", "2", "3", "4", "5", "6", "7"), {
      mode: "around",
      capped: true,
    });
    expect(shown.map((row) => row.id)).toEqual(["3", "4", "5"]);
  });
});
