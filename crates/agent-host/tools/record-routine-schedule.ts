// biome-ignore-all lint: fixture recorder script, run by hand; it feeds loose JSON to the code under test.
// Records tests/fixtures/routine-schedule.json: what the REAL `routineToolSchedule` of the Electron app
// (`src/backend/agent/routine-tools.ts`) says about right and wrong schedules (`error: null` for a right one).
// Run from the repo root:  bun crates/agent-host/tools/record-routine-schedule.ts
import { writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { routineToolSchedule } from "../../../src/backend/agent/routine-tools";

const here = dirname(fileURLToPath(import.meta.url));
const cases: unknown[] = [
  undefined, null, "daily", [], {}, { kind: "yearly" }, { kind: 3 },
  { kind: "daily" }, { kind: "daily", time: 9 }, { kind: "daily", time: "9:00" }, { kind: "daily", time: "09:00", timezone: "UTC" },
  { kind: "daily", time: "09:00", a: 1, b: 2 }, { kind: "daily", time: "09:00" },
  { kind: "hourly", minute: 60 }, { kind: "hourly", minute: 1.5 }, { kind: "hourly", minute: "5" }, { kind: "hourly", minute: -1 },
  { kind: "weekly", weekday: "monday", time: "25:00" }, { kind: "monthly", day: 0, time: "10:00" },
  { kind: "interval", amount: 5, unit: "weeks", anchorAt: "2026-01-01T00:00:00Z" }, { kind: "interval", amount: 5, unit: "hours" },
  { kind: "interval", amount: 5, unit: "hours", anchorAt: "soon" }, { kind: "interval", amount: 1, unit: "minutes", anchorAt: "2026-01-01T00:00:00Z" },
  { kind: "advanced", months: [], days: { kind: "every-day" }, time: { kind: "at-time", time: "10:00" } },
  { kind: "advanced", months: [1, 13], days: { kind: "days-of-week", days: ["mon", 7] }, time: { kind: "every", amount: 0, unit: "days" } },
  { kind: "advanced", months: [1], days: { kind: "weekends" }, time: "10:00" },
  { kind: "advanced", days: { kind: "days-of-month", days: [] }, time: { kind: "at-time", time: "10:00", extra: true } },
  { kind: "advanced", months: [1], days: { kind: "every-day" }, time: { kind: "every", amount: 1, unit: "minutes" } },
  { kind: "custom", expression: "" }, { kind: "custom" }, { kind: "custom", expression: "x".repeat(300) },
  { kind: "once", date: "2026-02-30", time: "10:00" }, { kind: "once", date: "30.12.2026", time: "10:00" }, { kind: "once", date: "2026-12-30", time: "10:00" },
  { kind: "advanced", months: Array.from({ length: 40 }, () => "x"), days: { kind: "every-day" }, time: { kind: "at-time", time: "10:00" } },
];

const answers = cases.map((schedule) => {
  try {
    routineToolSchedule(schedule);
    return { schedule, error: null };
  } catch (error: any) {
    return { schedule, error: error.message };
  }
});
writeFileSync(join(here, "../tests/fixtures/routine-schedule.json"), `${JSON.stringify(answers, null, 1)}\n`);
