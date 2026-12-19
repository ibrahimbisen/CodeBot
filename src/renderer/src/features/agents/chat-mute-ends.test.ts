import { describe, expect, test } from "vitest";
import { muteEndKey, readChatMuteEnds, reviewChatMuteEnds } from "./chat-mute-ends";

describe("chat mute end times of a joined server", () => {
  const ends = {
    [muteEndKey("s1", "over")]: 1_000,
    [muteEndKey("s1", "later")]: 9_000,
    [muteEndKey("s1", "turned-off")]: 9_000,
    [muteEndKey("s2", "other-server")]: 1_000,
  };

  test("an ended mute is turned on, a running one waits, one that is off is forgotten", () => {
    const review = reviewChatMuteEnds(ends, "s1", new Set(["over", "later"]), 5_000);
    expect(review.expired).toEqual(["over"]);
    expect(review.pending).toEqual([["later", 9_000]]);
    expect(review.kept).toEqual({ [muteEndKey("s1", "later")]: 9_000, [muteEndKey("s2", "other-server")]: 1_000 });
  });

  test("a bad store reads as empty", () => {
    expect(readChatMuteEnds({ getItem: () => "{oops" })).toEqual({});
    expect(readChatMuteEnds({ getItem: () => '{"a":1,"b":"x"}' })).toEqual({ a: 1 });
  });
});
