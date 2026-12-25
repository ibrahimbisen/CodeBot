import { describe, expect, test } from "vitest";
import { snapshotStart, windowedSnapshotMessages, windowModeOfPage } from "./conversation-merge";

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
      start: 0,
    });
    expect(shown.map((row) => row.id)).toEqual(["3", "4", "5"]);
  });
});

describe("a new state of an open chat", () => {
  const range = (from: number, to: number) => Array.from({ length: to - from }, (_, index) => String(from + index));
  const shown = (
    loaded: string[],
    sent: string[],
    options: { mode?: "latest" | "around"; hasOlder?: boolean } = {},
  ) => {
    const { mode = "latest", hasOlder } = options;
    const start = snapshotStart({ messages: rows(...sent), hasOlder }, rows(...sent));
    return windowedSnapshotMessages(rows(...loaded), rows(...sent), { mode, start }).map((row) => row.id);
  };

  test("the whole chat takes the place of the messages", () => {
    expect(shown(["1", "2", "3"], ["2", "3", "4"])).toEqual(["2", "3", "4"]);
  });

  test("older messages that did not fit into the snapshot stay", () => {
    expect(shown(["1", "2", "3"], ["2", "3", "4"], { hasOlder: true })).toEqual(["1", "2", "3", "4"]);
    expect(shown(["1", "2", "3"], ["2", "4"], { hasOlder: true })).toEqual(["1", "2", "4"]);
  });

  test("an old message that still waits does not take away the messages between it and the newest hundred", () => {
    const sent = ["10", ...range(50, 151)];
    expect(shown(range(0, 150), sent)).toEqual(range(0, 151));
    expect(shown(range(60, 150), sent)).toEqual(range(60, 151));
    expect(shown(range(5, 55), sent, { mode: "around" })).toEqual(range(5, 55));
    expect(shown([], sent)).toEqual(range(51, 151));
  });

  test("the old message shows its new state and its answer", () => {
    const sent = rows("10", "answer", ...range(50, 151));
    const start = snapshotStart({ messages: sent }, sent);
    const result = windowedSnapshotMessages(rows(...range(0, 150)), sent, { mode: "latest", start });
    expect(result.map((row) => row.id)).toEqual([...range(0, 11), "answer", ...range(11, 151)]);
    expect(result[10]).toBe(sent[0]);
  });

  test("a message that is taken out of the newest hundred goes away", () => {
    const without = (ids: string[]) => ids.filter((id) => id !== "100");
    expect(shown(range(0, 150), without(range(20, 150)))).toEqual(without(range(0, 150)));
  });

  test("the steps of a turn are one message", () => {
    const steps = { id: "thinking:t", itemIds: ["1", "2", "3"] };
    expect(snapshotStart({ messages: rows(...range(0, 102)) }, [...rows("0", "1"), steps, ...rows("4")])).toBe(2);
    expect(snapshotStart({ messages: rows(...range(0, 104)) }, [...rows("0"), steps, ...rows("4")])).toBe(2);
  });
});
