import {
  routineScheduleFromDraft,
  routineScheduleText,
  routineScheduleToDraft,
} from "@codebot/ui/features/conversation/routine-schedule-saved";
import { describe, expect, it } from "vitest";

const words = (expression: string) => routineScheduleText({ kind: "custom", expression }).replace(/\s/gu, " ");

describe("a routine with a cron rule", () => {
  it.each([
    ["0 2 * * *", "Every day at 2:00 AM"],
    ["30 9 * * 1-5", "Weekdays at 9:30 AM"],
    ["0 9 * * 6,0", "Weekends at 9:00 AM"],
    ["0 9 * * 1", "Every Monday at 9:00 AM"],
    ["5 21 * * 7", "Every Sunday at 9:05 PM"],
    ["0 9 31 * *", "Day 31 of every month at 9:00 AM"],
    ["15 6 29 2 *", "Every year on February 29 at 6:15 AM"],
  ])("says %s as %s", (expression, expected) => {
    expect(words(expression)).toBe(expected);
  });

  it.each([
    "0 9 30 2 *",
    "0 9 1 * 1",
    "0 24 * * *",
    "60 9 * * *",
    "0 9 0 * *",
    "0 9,17 * * *",
    "0 9 * *",
    "0 9 * * 1#1",
  ])("shows %s as it is, because the app has no words for it", (expression) => {
    expect(words(expression)).toBe(`Cron ${expression}`);
  });

  it("keeps its time and days when it is saved from the simple fields", () => {
    const saved = (expression: string) =>
      routineScheduleFromDraft(routineScheduleToDraft({ kind: "custom", expression }));
    expect(saved("0 2 * * *")).toEqual({ kind: "daily", time: "02:00" });
    expect(saved("30 9 * * 1-5")).toEqual({ kind: "weekdays", time: "09:30" });
    expect(saved("5 21 * * 7")).toEqual({ kind: "weekly", weekday: 0, time: "21:05" });
    expect(saved("0 9 31 * *")).toEqual({ kind: "monthly", day: 31, time: "09:00" });
  });
});

describe("a routine that runs one time", () => {
  it("says the year only when it is another year", () => {
    const year = new Date().getFullYear();
    const once = (date: string) => routineScheduleText({ kind: "once", date, time: "23:06" }).replace(/\s/gu, " ");
    expect(once(`${year}-03-03`)).toMatch(/^Once on \w{3}, Mar 3 at 11:06 PM$/u);
    expect(once("2031-03-03")).toBe("Once on Mon, Mar 3, 2031 at 11:06 PM");
  });
});
