// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: the tests read JSON replies of the Rust helpers and pass partial fakes.
// QA (QA-WT): routine schedules, TypeScript (`packages/team-client/src/routine-schedule.ts`, V8 Intl + ICU tz data)
// against the Rust port (`crates/workflows/src/schedule.rs`, `zone.rs`: jiff on the system tz database) through the
// real `workflows-probe`.
// Every case runs both sides on the same input and compares the instant or the error text.
// Known differences are pinned with `it.fails` and recorded in 69bec9a41:docs/rust-migration/status/qa-workflows-team-services.md.
import { existsSync, writeFileSync } from "node:fs";
import {
  collapseMissedOccurrences,
  nextRoutineOccurrence,
  normalizeRoutineSchedule,
  routineOnceInstant,
  validateRoutineSchedule,
  validateStoredRoutineSchedule,
} from "@codebot/team-client/routine-schedule";
import { afterAll, describe, expect, it } from "vitest";
import { RustWorkflowsClient, resolveWorkflowsProbeBinary } from "./workflows";

type Outcome = { ok: unknown } | { error: string };

function ts(run: () => unknown): Outcome {
  try {
    const value = run();
    return { ok: value instanceof Date ? value.toISOString() : value };
  } catch (error) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
}

async function rust(run: () => Promise<unknown>): Promise<Outcome> {
  try {
    return { ok: await run() };
  } catch (error) {
    return { error: error instanceof Error ? error.message : String(error) };
  }
}

const iso = (ms: number) => new Date(ms).toISOString();
const at = (text: string) => new Date(text);

const probe = resolveWorkflowsProbeBinary();
const haveProbe = existsSync(probe);
let client: RustWorkflowsClient | undefined;
function rpc(): RustWorkflowsClient {
  client ??= new RustWorkflowsClient(probe);
  return client;
}
afterAll(() => client?.stop());

// biome-ignore lint/suspicious/noExplicitAny: schedules are JSON on purpose (invalid shapes included).
type Json = any;

async function next(schedule: Json, timezone: string, after: Date) {
  const left = ts(() => nextRoutineOccurrence(schedule, timezone, after));
  const right = await rust(async () => {
    const reply = (await rpc().request("workflows:schedule.next", {
      schedule,
      timezone,
      afterMs: after.getTime(),
    })) as { ms: number };
    return iso(reply.ms);
  });
  return { left, right };
}

async function validate(schedule: Json, timezone: string, stored = false) {
  const left = ts(() =>
    stored ? validateStoredRoutineSchedule(schedule, timezone) : validateRoutineSchedule(schedule, timezone),
  );
  const right = await rust(async () => {
    await rpc().request("workflows:schedule.validate", { schedule, timezone, stored });
    return undefined;
  });
  return { left, right };
}

async function once(date: string, time: string, timezone: string) {
  const left = ts(() => routineOnceInstant({ kind: "once", date, time }, timezone));
  const right = await rust(async () => {
    const reply = (await rpc().request("workflows:schedule.once", { date, time, timezone })) as { ms: number };
    return iso(reply.ms);
  });
  return { left, right };
}

async function collapse(schedule: Json, timezone: string, from: Date, now: Date) {
  const left = ts(() => {
    const r = collapseMissedOccurrences(schedule, timezone, from, now);
    return [r.scheduledFor.toISOString(), r.nextRunAt.toISOString()];
  });
  const right = await rust(async () => {
    const r = (await rpc().request("workflows:schedule.collapse", {
      schedule,
      timezone,
      fromMs: from.getTime(),
      nowMs: now.getTime(),
    })) as { scheduledForMs: number; nextRunAtMs: number };
    return [iso(r.scheduledForMs), iso(r.nextRunAtMs)];
  });
  return { left, right };
}

async function expectSame(pair: Promise<{ left: Outcome; right: Outcome }>) {
  const { left, right } = await pair;
  expect(right).toEqual(left);
}

const daily = (time: string) => ({ kind: "daily", time });

describe.skipIf(!haveProbe)("QA schedules: TS vs Rust", () => {
  describe("DST zones (matching)", () => {
    const zones = [
      "America/New_York",
      "Europe/London",
      "Europe/Berlin",
      "Australia/Lord_Howe", // 30-minute DST
      "Pacific/Chatham", // +12:45 / +13:45
      "America/St_Johns", // -03:30 / -02:30
      "Asia/Kathmandu", // +05:45, no DST
      "America/Santiago", // changes at 24:00
      // America/Havana (changes at 00:00 -> 01:00): under "known differences" (QA finding #11).
      "Asia/Beirut",
      "Antarctica/Troll", // +00 / +02
      "Pacific/Apia",
      "America/Asuncion",
      "Asia/Tehran",
    ];
    const times = ["00:00", "00:30", "01:00", "01:30", "02:00", "02:15", "02:30", "02:59", "03:00", "23:30"];
    const afters = [
      "2026-03-07T00:00:00.000Z",
      "2026-03-28T12:00:00.000Z",
      "2026-04-04T00:00:00.000Z",
      "2026-09-05T00:00:00.000Z",
      "2026-09-26T00:00:00.000Z",
      "2026-10-03T12:00:00.000Z",
      "2026-10-24T00:00:00.000Z",
      "2026-10-31T12:00:00.000Z",
    ];
    for (const zone of zones) {
      it(`daily times around the 2026 changes in ${zone}`, async () => {
        for (const time of times) {
          for (const after of afters) {
            let cursor = at(after);
            // Walk 3 runs forward, so repeated and skipped local times are crossed.
            for (let step = 0; step < 3; step += 1) {
              const { left, right } = await next(daily(time), zone, cursor);
              expect({ zone, time, after: cursor.toISOString(), right }).toEqual({
                zone,
                time,
                after: cursor.toISOString(),
                right: left,
              });
              if (!("ok" in left)) break;
              cursor = new Date(left.ok as string);
            }
          }
        }
      });
    }

    it("hourly, every-n and custom cron across DST in New York and Lord Howe", async () => {
      const schedules: Json[] = [
        { kind: "hourly", minute: 0 },
        { kind: "hourly", minute: 45 },
        { kind: "custom", expression: "*/20 1-3 * * *" },
        { kind: "custom", expression: "30 2 * * 0" },
        {
          kind: "advanced",
          months: [3, 4, 10, 11],
          days: { kind: "days-of-week", days: [0] },
          time: { kind: "every", amount: 30, unit: "minutes" },
        },
        {
          kind: "advanced",
          months: [3, 11],
          days: { kind: "every-day" },
          time: { kind: "every", amount: 2, unit: "hours" },
        },
      ];
      for (const zone of ["America/New_York", "Australia/Lord_Howe"]) {
        for (const schedule of schedules) {
          for (const after of ["2026-03-08T05:00:00.000Z", "2026-11-01T04:30:00.000Z", "2026-04-04T14:00:00.000Z"]) {
            let cursor = at(after);
            for (let step = 0; step < 8; step += 1) {
              const { left, right } = await next(schedule, zone, cursor);
              expect({ zone, schedule, after: cursor.toISOString(), right }).toEqual({
                zone,
                schedule,
                after: cursor.toISOString(),
                right: left,
              });
              if (!("ok" in left)) break;
              cursor = new Date(left.ok as string);
            }
          }
        }
      }
    });

    it("one-time routines in skipped and repeated local times", async () => {
      const cases: Array<[string, string, string]> = [
        ["2026-03-08", "02:30", "America/New_York"],
        ["2026-03-08", "02:00", "America/New_York"],
        ["2026-11-01", "01:30", "America/New_York"],
        ["2026-04-05", "02:15", "Australia/Lord_Howe"],
        ["2026-10-04", "02:15", "Australia/Lord_Howe"],
        ["2026-09-06", "00:00", "America/Santiago"],
        ["2026-03-08", "00:30", "America/Havana"],
        ["2026-09-27", "02:45", "Pacific/Chatham"],
        ["2100-02-28", "12:00", "UTC"],
        ["0100-01-01", "00:00", "UTC"],
        ["9999-12-31", "23:59", "Pacific/Kiritimati"],
      ];
      for (const [date, time, zone] of cases) {
        const { left, right } = await once(date, time, zone);
        expect({ date, time, zone, right }).toEqual({ date, time, zone, right: left });
      }
    });

    it("collapsing missed runs over DST changes", async () => {
      const cases: Array<[Json, string, string, string]> = [
        [daily("02:30"), "America/New_York", "2026-03-01T00:00:00.000Z", "2026-03-20T00:00:00.000Z"],
        [daily("01:30"), "America/New_York", "2026-10-25T00:00:00.000Z", "2026-11-01T06:00:00.000Z"],
        [{ kind: "hourly", minute: 15 }, "Europe/London", "2026-10-24T20:00:00.000Z", "2026-10-25T03:00:00.000Z"],
        [
          { kind: "interval", amount: 7, unit: "hours", anchorAt: "2026-01-01T00:00:00.000Z" },
          "UTC",
          "2026-01-01T00:00:00.000Z",
          "2026-02-01T00:00:00.000Z",
        ],
        [
          { kind: "weekly", weekday: 0, time: "02:30" },
          "Europe/Berlin",
          "2026-03-01T00:00:00.000Z",
          "2026-04-01T00:00:00.000Z",
        ],
      ];
      for (const [schedule, zone, from, now] of cases) {
        const { left, right } = await collapse(schedule, zone, at(from), at(now));
        expect({ schedule, zone, right }).toEqual({ schedule, zone, right: left });
      }
    });
  });

  describe("cron syntax and error texts (matching)", () => {
    const expressions = [
      "0x1F * * * *",
      "1e1 * * * *",
      "+5 * * * *",
      "5. * * * *",
      ".5 * * * *",
      "-5 * * * *",
      "5- * * * *",
      "*/0 * * * *",
      "*/ * * * *",
      "1/2/3 * * * *",
      "1,,2 * * * *",
      ", * * * *",
      "  0   0 * * *  ",
      "0 0 * * 7",
      "0 0 * * 0-7",
      "0 0 * * 5-7",
      "0 0 31 2 *",
      "0 0 30 2 *",
      "0 0 29 2 *",
      "0 0 * * 8",
      "0 0 * * *",
      "0 0 * * *",
      "0\u0085 0 * * *",
      "０ 0 * * *",
      "Infinity * * * *",
      "1-Infinity * * * *",
      "60 * * * *",
      "0 24 * * *",
      "0 0 0 * *",
      "0 0 * 13 *",
      "5-1 * * * *",
      "1-2-3 * * * *",
      "*/7 * * * *",
      "0-59/59 * * * *",
      "*/2,*/3 * * * *",
      "0 0 1,15 * 1",
      "0 0 13 * 5",
      "0 9 * * 1-5",
      "0 9 * * *",
      "* * * *",
      "* * * * * *",
      "",
      "   ",
      "0 0 1 1 * extra",
      "00 09 * * *",
      "0 0 * * 1/2",
      "0 0 1-31/10 * *",
      "0 0 L * *",
      "0 0 ? * *",
      "@daily",
    ];
    it("validate (save) and stored validation give the same answer and text", async () => {
      for (const expression of expressions) {
        for (const stored of [false, true]) {
          const { left, right } = await validate({ kind: "custom", expression }, "UTC", stored);
          expect({ expression, stored, right }).toEqual({ expression, stored, right: left });
        }
      }
    });
    it("next run of custom expressions", async () => {
      for (const expression of expressions) {
        const { left, right } = await next(
          { kind: "custom", expression },
          "Europe/Paris",
          at("2026-12-09T10:07:00.000Z"),
        );
        expect({ expression, right }).toEqual({ expression, right: left });
      }
    });
    it("schedule shapes and their texts", async () => {
      const shapes: Json[] = [
        null,
        {},
        { kind: "daily", time: "9:00" },
        { kind: "daily", time: "24:00" },
        { kind: "daily", time: "23:59" },
        { kind: "daily", time: "23:59\n" },
        { kind: "hourly", minute: 59.5 },
        { kind: "hourly", minute: -0 },
        { kind: "hourly", minute: "5" },
        { kind: "weekly", weekday: 7, time: "10:00" },
        { kind: "monthly", day: 31, time: "10:00" },
        { kind: "monthly", day: 30, time: "10:00" },
        { kind: "interval", amount: 2, unit: "minutes", anchorAt: "2026-01-01T00:00:00.000Z" },
        { kind: "interval", amount: 3, unit: "minutes", anchorAt: "2026-01-01T00:00:00.000Z" },
        { kind: "interval", amount: 100000, unit: "days", anchorAt: "2026-01-01T00:00:00.000Z" },
        { kind: "interval", amount: 100001, unit: "days", anchorAt: "2026-01-01T00:00:00.000Z" },
        { kind: "interval", amount: 1, unit: "weeks", anchorAt: "2026-01-01T00:00:00.000Z" },
        {
          kind: "advanced",
          months: [2],
          days: { kind: "days-of-month", days: [30, 31] },
          time: { kind: "at-time", time: "10:00" },
        },
        {
          kind: "advanced",
          months: [1],
          days: { kind: "every-day" },
          time: { kind: "every", amount: 2, unit: "minutes" },
        },
        {
          kind: "advanced",
          months: [1],
          days: { kind: "every-day" },
          time: { kind: "every", amount: 50, unit: "minutes" },
        },
        {
          kind: "advanced",
          months: [1],
          days: { kind: "every-day" },
          time: { kind: "every", amount: 1, unit: "days" },
        },
        { kind: "advanced", months: [], days: { kind: "every-day" }, time: { kind: "at-time", time: "10:00" } },
        { kind: "once", date: "2026-02-29", time: "10:00" },
        { kind: "once", date: "2028-02-29", time: "10:00" },
        { kind: "once", date: "2026-12-08", time: "10:00" },
        { kind: "custom", expression: "x".repeat(256) },
        { kind: "custom", expression: `0 0 * * *${" ".repeat(246)}` },
        { kind: "custom", expression: `0 0 * * *${"\u{1F600}".repeat(123)}` },
        { kind: "nope" },
      ];
      for (const schedule of shapes) {
        for (const stored of [false, true]) {
          const { left, right } = await validate(schedule, "UTC", stored);
          expect({ schedule, stored, right }).toEqual({ schedule, stored, right: left });
        }
        const { left, right } = await next(schedule, "UTC", at("2026-12-09T10:07:00.000Z"));
        expect({ schedule, right }).toEqual({ schedule, right: left });
      }
    });
    it("normalize keeps readable anchors and replaces unreadable ones with now", async () => {
      const now = at("2026-12-09T10:07:00.000Z");
      for (const anchorAt of ["2026-01-01T00:00:00.000Z", "garbage", "", "2026-13-01T00:00:00Z"]) {
        const schedule = { kind: "interval", amount: 5, unit: "minutes", anchorAt };
        const left = ts(() => normalizeRoutineSchedule(schedule as Json, now));
        const right = await rust(() =>
          rpc().request("workflows:schedule.normalize", { schedule, nowMs: now.getTime() }),
        );
        expect({ anchorAt, right }).toEqual({ anchorAt, right: left });
      }
    });
  });

  // Each `it.fails` holds cases where the two sides differ today (bug numbers as in the status file); the other tests
  // here are regression tests of QA bugs fixed during the QA run. The TS value is the reference: the app ran these
  // routines in TypeScript so far.
  describe("known differences", () => {
    const after = at("2026-12-09T10:07:00.000Z");

    // QA bug #1 (fixed during QA): chrono-tz 0.10.4 compiles tzdata 2025b in; V8 reads ICU tzdata (2026e in Node 24.24). Since tzdata 2026a
    // Morocco stays on +00 after Ramadan 2026 and British Columbia, Alberta and Manitoba keep daylight time all year.
    it("daily and one-time routines in zones whose rules changed in tzdata 2026", async () => {
      await expectSame(next(daily("09:00"), "Africa/Casablanca", at("2026-12-09T00:00:00.000Z")));
      await expectSame(next(daily("09:00"), "Africa/Casablanca", at("2026-09-25T00:00:00.000Z")));
      await expectSame(once("2027-01-15", "09:00", "Africa/Casablanca"));
      await expectSame(next(daily("09:00"), "America/Vancouver", at("2026-12-09T00:00:00.000Z")));
      await expectSame(next(daily("09:00"), "America/Edmonton", at("2026-12-09T00:00:00.000Z")));
    });

    it("the same zones before the 2026 changes", async () => {
      await expectSame(next(daily("09:00"), "Africa/Casablanca", at("2026-06-01T00:00:00.000Z")));
      await expectSame(next(daily("09:00"), "America/Vancouver", at("2026-07-01T00:00:00.000Z")));
    });

    // QA bug #2 (fixed during QA): schedule.rs `parse_timezone` takes exact IANA names only. `Intl.DateTimeFormat` (V8) also takes any
    // letter case, the offset zones of ECMA-402 and the SystemV links.
    it("time zone names in another letter case", async () => {
      for (const zone of ["america/new_york", "AMERICA/NEW_YORK", "utc", "europe/london"])
        await expectSame(next(daily("09:00"), zone, after));
    });
    it("offset time zones", async () => {
      for (const zone of ["+01:00", "+0100", "+01", "-05:30", "-00:00"])
        await expectSame(next(daily("09:00"), zone, after));
    });
    it("SystemV time zone links", async () => {
      await expectSame(next(daily("09:00"), "SystemV/EST5", after));
    });
    it("names both sides refuse, with the same text", async () => {
      for (const zone of ["", "Local", "+24:00", "Mars/Olympus", "America/New York", "+1:00"])
        await expectSame(next(daily("09:00"), zone, after));
    });

    // QA bug #3 (fixed during QA): `parse_js_date` reads the ISO form only; `Date.parse` (V8) also reads day overflow, RFC 2822, US dates and
    // expanded years, refuses a leading space, and reads a date-time without an offset as LOCAL time.
    const interval = (anchorAt: string, amount = 5, unit = "minutes") => ({ kind: "interval", amount, unit, anchorAt });
    it("interval anchors in the other forms Date.parse reads", async () => {
      for (const anchorAt of [
        "2026-02-30T00:00:00Z",
        "2026-02-30",
        "Tue, 08 Dec 2026 10:00:00 GMT",
        "12/08/2026",
        "+002026-12-08T10:00:00Z",
      ])
        await expectSame(next(interval(anchorAt), "UTC", after));
    });
    it("an interval anchor with a leading space is invalid", async () => {
      await expectSame(next(interval(" 2026-12-08T10:00:00Z"), "UTC", after));
    });
    // Both sides on a computer in America/Chicago: this process, and a probe started with the same TZ (in the app the
    // sidecar inherits the zone of the app).
    it("an interval anchor without an offset is local time of the computer", async () => {
      const zone = process.env.TZ;
      process.env.TZ = "America/Chicago";
      const local = new RustWorkflowsClient(probe);
      try {
        expect(new Date("2026-12-08T10:00:00").toISOString()).toBe("2026-12-08T16:00:00.000Z");
        const schedule = interval("2026-12-08T10:00:00", 7, "hours");
        const left = ts(() => nextRoutineOccurrence(schedule as Json, "UTC", after));
        const right = await rust(async () => {
          const reply = (await local.request("workflows:schedule.next", {
            schedule,
            timezone: "UTC",
            afterMs: after.getTime(),
          })) as { ms: number };
          return iso(reply.ms);
        });
        expect(right).toEqual(left);
      } finally {
        local.stop();
        if (zone === undefined) delete process.env.TZ;
        else process.env.TZ = zone;
      }
    });
    it("ISO anchors with an offset match", async () => {
      for (const anchorAt of ["2026-12-08T10:00:00Z", "2026-12-08T10:00:00.123+01:00", "2026-12-08", "2026-12", "2026"])
        await expectSame(next(interval(anchorAt, 7, "hours"), "UTC", after));
    });

    // QA bug #5 (low, fixed during QA): at the end of the JS date range TS throws `Invalid time value` (toISOString of an invalid Date).
    it("the error text at the end of the date range", async () => {
      await expectSame(next({ kind: "hourly", minute: 0 }, "UTC", new Date(8.64e15 - 3_600_000)));
    });

    // QA finding #11: the Rust schedule reads tzdata 2026f (macOS system database, jiff-tzdb 1.0.0 on Windows), which
    // keeps Cuba on -04 from 2026-03-08 to 2027-11-07; Node 24.24 and Electron 45.3 (ICU, tzdata 2026e) fall back to
    // -05 on 2026-11-01. Before November both data versions agree.
    it("Havana daily routines around the March 2026 change", async () => {
      for (const time of ["00:00", "00:30", "01:00", "09:00"])
        for (const from of ["2026-03-07T00:00:00.000Z", "2026-03-08T00:00:00.000Z", "2026-10-30T00:00:00.000Z"])
          await expectSame(next(daily(time), "America/Havana", at(from)));
    });
    it.fails("Havana daily routines after 2026-11-01", async () => {
      await expectSame(next(daily("09:00"), "America/Havana", after));
    });
  });

  describe("discovery", () => {
    it("prints every difference", async () => {
      const rows: unknown[] = [];
      const record = async (name: string, pair: Promise<{ left: Outcome; right: Outcome }>) => {
        const { left, right } = await pair;
        if (JSON.stringify(left) !== JSON.stringify(right)) rows.push({ name, ts: left, rust: right });
      };
      // Time zone names V8 accepts: other letter case, offsets, links.
      for (const zone of [
        "america/new_york",
        "AMERICA/NEW_YORK",
        "utc",
        "+01:00",
        "+0100",
        "-05:30",
        "+01",
        "-00:00",
        "+24:00",
        "Etc/GMT+5",
        "EST5EDT",
        "US/Eastern",
        "Asia/Calcutta",
        "Europe/Kyiv",
        "Factory",
        "",
        "Local",
        "SystemV/EST5",
      ]) {
        await record(`zone ${zone}`, next(daily("09:00"), zone, at("2026-12-09T10:07:00.000Z")));
      }
      // Casablanca around Ramadan and the 2026 change.
      for (const after of [
        "2026-02-10T00:00:00.000Z",
        "2026-03-01T00:00:00.000Z",
        "2026-06-01T00:00:00.000Z",
        "2026-09-25T00:00:00.000Z",
        "2026-12-09T00:00:00.000Z",
        "2027-02-10T00:00:00.000Z",
        "2028-02-01T00:00:00.000Z",
      ]) {
        await record(`casablanca daily 09:00 after ${after}`, next(daily("09:00"), "Africa/Casablanca", at(after)));
      }
      await record("casablanca once", once("2027-01-15", "09:00", "Africa/Casablanca"));
      // Interval anchors that Date.parse reads.
      for (const anchorAt of [
        "2026-02-30T00:00:00Z",
        "2026-02-30",
        "2026-12-08T10:00:00",
        "Tue, 08 Dec 2026 10:00:00 GMT",
        " 2026-12-08T10:00:00Z",
        "+002026-12-08T10:00:00Z",
        "2026-12",
        "2026",
        "2026-12-08T24:00:00Z",
        "2026-12-08T10:00:00.1234Z",
        "2026-12-08T10:00:00+0100",
        "12/08/2026",
        "2026-12-08T10:00:60Z",
      ]) {
        await record(
          `interval anchor ${JSON.stringify(anchorAt)}`,
          next({ kind: "interval", amount: 5, unit: "minutes", anchorAt }, "UTC", at("2026-12-09T10:07:00.000Z")),
        );
      }
      // Year bounds.
      await record("daily at year 9999 end", next(daily("09:00"), "UTC", new Date(253402300799999)));
      await record("hourly at max date", next({ kind: "hourly", minute: 0 }, "UTC", new Date(8.64e15 - 3_600_000)));
      if (process.env.QA_DISCOVERY_OUT) writeFileSync(process.env.QA_DISCOVERY_OUT, JSON.stringify(rows, null, 1));
    });
  });
});
