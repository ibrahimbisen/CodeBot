import { createFormat } from "@codebot/i18n";
import { describe, expect, it } from "vitest";

const time = { hour: "2-digit", minute: "2-digit" } as const;
const morning = new Date(2026, 0, 1, 7, 6);

describe("a time of the day", () => {
  it("has no zero in front in a 12-hour format", () => {
    expect(createFormat("en", "en-US").date(morning, time)).toMatch(/^7:06\sAM$/);
    expect(createFormat("en", "en-US").date(morning, { ...time, hourCycle: "h23" })).toBe("07:06");
  });

  it("keeps the zero in a 24-hour format", () => {
    expect(createFormat("en", "en-GB").date(morning, time)).toBe("07:06");
    expect(createFormat("en", "en-US-u-hc-h23").date(morning, time)).toBe("07:06");
  });
});
