# QA-WT: workflows, team, services (independent tests)

Tester: QA-WT. Scope: `crates/workflows` (schedule, answers, project rules), `crates/team` (host, store, tz), the
finished skill methods of `crates/services`, and their TypeScript routing. Until 22:10 only new test files were added.
Then the coordinator gave QA-WT three follow-ups with their fixes (the U+2028/U+2029 framing class, the Team HTTP
differential with CODEBOT_RUST_TEAM off and on, random codec inputs): #12-#14 were found and fixed by QA-WT (section
"Fixes by QA-WT"); no other product code was changed by QA-WT. Every bug below has a test. An open bug's test fails
and is marked `#[ignore = "QA bug #n"]` (Rust) or `it.fails` (vitest), so the suites stay green until the fix lands;
remove the mark with the fix. The tests of fixed bugs are regression tests.

Reference engine: the app's own Electron 45.3.0 (`ELECTRON_RUN_AS_NODE=1 node_modules/electron/dist/...`): Node
24.22.2, V8 15.6, ICU 78.2, tzdata 2026e. The vitest runs use Node 24.24 (same ICU major, tzdata 2026e).

## How to run

```sh
# --include-ignored also runs the open #11 test, which fails where the system tz data is 2026f
cargo test -p codebot-workflows --offline --test qa_schedule --test qa_rules --test qa_answers -- --include-ignored
cargo test -p codebot-team --offline --test qa_host --test qa_tz --test qa_codec -- --include-ignored
cargo test -p codebot-services --offline --test qa_skill_paths
# probes in $CARGO_TARGET_DIR/debug (workflows-probe, codebot-main-db)
CARGO_TARGET_DIR=... vitest run src/main/rust-bridge/qa-workflows-schedule.test.ts \
  src/main/rust-bridge/qa-workflows-answers.test.ts src/main/rust-bridge/qa-workflows-framing.test.ts \
  src/main/rust-bridge/qa-services-skill-paths.test.ts
# also in $CARGO_TARGET_DIR/debug: codebot-core, team-probe, codebot-os-host, codebot-remote-host, codebot-db-host,
# catalog-probe. QA_TEAM_HTTP_OUT=<prefix> writes every request with both answers to <prefix>.{bare,cb}.json;
# QA_FUZZ_CASES (600) and QA_FUZZ_SEED (20261209) set the random cases.
CARGO_TARGET_DIR=... vitest run src/main/rust-bridge/qa-line-framing.test.ts \
  src/main/rust-bridge/qa-team-http.test.ts src/main/rust-bridge/qa-team-codec-fuzz.test.ts
node crates/workflows/tests/qa/record-tz-offsets.cjs   # re-record tz-offsets.json from the running engine
```

## Bugs (ranked)

Status (2026-12-09, 19:20): fixed during the QA run: #1, #2, #3, #5, #6, #7, #8, #10 and the probe part of #4 by
REV-WT (section "Fixes"), the `db-sync.ts` part of #4 by REV-BD, #9 by SVC2. QA-WT re-ran every QA test against
the fixed code and the rebuilt probe (Rust: workflows 8 + 1 ignored, rules 3, answers 2, team 9, services 2; vitest:
4 files, 45 passed + 1 expected fail) and confirmed each fix. Left: #11 (found after the fixes, below), which REV-WT
accepted: Rust follows the computer's tz data on purpose. The sections keep the original findings; the tests of fixed
bugs are regression tests now. Re-verified after the 19:35 pause (22:07, `db-sync.ts` changed at 19:29): the same
results; clippy of the six Rust QA files and a scoped `tsc` of the four vitest files are clean.

Status (2026-12-09, 23:40): #12, #13 and #14 come from the follow-ups and were fixed by QA-WT. Each test failed before
its fix in a logged run (#12: the Rust helpers at 22:16, the servers on this computer at 23:04; #13 and #14: 22:47,
the audit route at 23:05) and passes after it. After the fixes: `cargo test -p codebot-team` (every test file) and
`cargo clippy -p codebot-team --all-targets` are clean (23:21); vitest of the three new files with the tests of every
changed reader (local servers, services, db, catalog, remote, messaging; 13 files, 23:21) passed except the HTTP test,
which then still failed on faults of its own (a set-up the store refuses, a fake callback of the wrong shape, a step
whose outcome depends on timing); with those fixed the three new files pass (23:33, 37 tests). `tsc -p
tsconfig.node.json` is clean, and biome is clean for the changed lines.

### #9 FIXED (high, security, TypeScript side; flag off differs from flag on): skill lock slug leaves the workspace

- Where: `src/main/skill-marketplace-service.ts` `isLockEntry` (~line 1288: `slug` is any string; only `folders`
  are checked with `SKILL_FOLDER_PATTERN`), `assertSkillPaths` (~1334, refuses links only), `removeFolder` (~861,
  `rm(target, { recursive: true, force: true })`).
- Scenario: `.codebot/skills-lock.json` in the agent workspace (the agent can write it) holds an entry with
  `"slug": "../../../victim"`; the user removes that skill.
- Expected (Rust port, `skill_lock.rs` `check_entry_folders` / `is_plain_folder_name`): "The installed skill record is
  invalid. It was left unchanged.", nothing removed. Actual on the TypeScript path (CODEBOT_RUST_SERVICES off, or
  `RustServicesNotRun` fallback when the sidecar is busy or missing): `<workspace>/../victim` is removed recursively.
- Tests: `src/main/rust-bridge/qa-services-skill-paths.test.ts` (was `it.fails` + a test that showed the removal;
  since SVC2's fix: uninstall and setEnabled refuse with the Rust text and leave the lock, other non-plain names are
  refused; all pass), `crates/services/tests/qa_skill_paths.rs` (Rust refuses; passes).
- Fix idea: check `slug` like the folders (`SKILL_FOLDER_PATTERN`) in `isLockEntry`, or resolve and require the target
  inside the workspace in `assertSkillPaths`.

### #6 FIXED (high for the first item): JS vs Rust white space in the team host (and one workflows function)

JS `trim` removes U+FEFF and keeps U+0085; Rust `str::trim` keeps U+FEFF and removes U+0085.
- Sign-in limit bypass: `crates/team/src/auth.rs:270` (`RateLimiter::check` keys on `username.trim()`), while
  `TeamStore::login` (`store.rs:1230`) looks the member up with `js_trim`. With CODEBOT_RUST_TEAM on, after 5 failed
  sign-ins "owner.one\u{feff}", "owner.one\u{feff}\u{feff}", ... each start a fresh counter for the same account.
  TS: 429 for all of them (key `username.trim().toLowerCase()` is "owner.one"). Rust: 400 (tries go on). Mixing
  U+FEFF with spaces at either end gives more names than the limiter holds, so one address gets up to
  `RATE_LIMIT_CAPACITY` (10,000) x 5 password guesses per 15 minutes for one account instead of 5.
- `host.rs:679` `string_field` (`!text.trim().is_empty()`): username "\u{feff}" gives Rust "The username or password
  is incorrect." (and counts a try), TS "username is required."; password "\u{feff}" likewise; username "\u{85}" gives
  Rust "username is required.", TS "The username or password is incorrect.".
- `host.rs:736` `first_header_value` (`.trim()`): protocol header "8\u{85}" (Node gives a raw 0x85 byte as U+0085)
  passes in Rust (200), TS answers 400 `protocol_error` (`Number("8\u0085")` is NaN).
- `crates/workflows/src/project.rs:49` `validate_name` trims U+0085 ("\u{85}" is refused, TS keeps it). Not on an app
  path today (probe method `workflows:project.name` only).
- Tests: `crates/team/tests/qa_host.rs` (3 ignored; the ASCII control passes), `crates/workflows/tests/qa_rules.rs`
  (1 ignored).
- Fix idea: use a `js_trim` (as `store.rs:539` does) in `auth.rs`, `host.rs` and `project.rs`.

### #10 FIXED (high): a workflow check with a non-ASCII value panics

- Where: `crates/workflows/src/answers.rs:858` `unquote`: `let inner = &value[1..value.len() - 1];` runs before the
  quote test, with byte indexes.
- Scenario: a check node "title = café", "title is ſtraße", "title contains 😀", "title = é" (the compared value starts
  or ends with a character of 2+ UTF-8 bytes). Found by the seeded fuzz (`" is  iſ TagséTags😀"`).
- Expected (TS `parseWorkflowCheck`): the parsed check. Actual: panic "byte index N is not a char boundary".
  `plan.rs:287` reads node checks with `parse_check`, so with CODEBOT_RUST_WORKFLOWS on the Rust plan of every run with
  such a check fails ("The endpoint panicked.") and TS plans it instead (logged); without TS (Tauri) the run cannot be
  planned. The probe process exits.
- Tests: `crates/workflows/tests/qa_answers.rs` (1 ignored, control passes), `qa-workflows-answers.test.ts`
  ("checks whose values start or end with a non-ASCII character", `it.fails`).
- Fix idea: take `inner` only after `first`/`last` are known quotes, with `first.len_utf8()` / `last.len_utf8()`.

### #1 FIXED (high): stale tz rules in the schedule (chrono-tz 0.10.4 = tzdata 2025b; the app has 2026e)

- Where: `crates/workflows/src/schedule.rs:9` (`chrono_tz::Tz`), `Cargo.toml` `chrono-tz = "0.10"`.
- Scenario: daily or one-time routines in zones whose rules changed in tzdata 2026a-e. 7 zones differ 2025-2031:
  Africa/Casablanca and Africa/El_Aaiun (+00 after Ramadan 2026, chrono-tz +01), America/Vancouver, Edmonton, Inuvik,
  Winnipeg (no fall-back on 2026-11-01), Europe/Chisinau (transition hour).
- Expected vs actual: Casablanca daily 09:00 after 2026-12-09: TS 2026-12-09T09:00Z, Rust 08:00Z; Vancouver daily
  09:00: TS 16:00Z, Rust 17:00Z; once 2027-01-15 09:00 Casablanca: TS 09:00Z, Rust 08:00Z. Routines fire an hour off
  today (2026-12-09).
- Tests: `crates/workflows/tests/qa_schedule.rs` (`chrono_tz_offsets_match_v8_2025_to_2031` against
  `tests/qa/tz-offsets.json`, recorded by `tests/qa/record-tz-offsets.cjs`; Casablanca case),
  `qa-workflows-schedule.test.ts` ("daily and one-time routines in zones whose rules changed").
- Note: `local_time.rs` already moved `routineLocalTime` to jiff (system tz database) for the same reason; the
  schedule still uses chrono-tz.

### #4 FIXED (high, app-wide transport; found here, belongs to the DB bridge): U+2028/U+2029 cut reply lines

- REV-BD (2026-12-09): the `db-sync.ts` part is fixed (the worker ends reply lines at "\n" only, bytes); the two
  memory cases in `qa-workflows-framing.test.ts` are plain `it` now. `browser.ts` (`RustBrowserHost`) had the same
  readline framing and is fixed the same way; `catalog-sync.ts`, `os.ts` and `remote.ts` still use readline.
- Where: `src/main/rust-bridge/db-sync.ts:37` (worker: `createInterface(...).on("line")`) and
  `src/main/rust-bridge/workflows.ts:68` (`RustWorkflowsClient`, test helper today). node:readline ends a line at
  U+2028 and U+2029 too; serde_json writes them raw. Both halves fail `JSON.parse` and are dropped.
- Scenario: any synchronous DB call whose reply holds U+2028 (pasted text: a memory, a workflow title, a routine prompt).
- Expected: the reply. Actual: the main thread is blocked in `Atomics.wait` for the whole time-out (60 s in the app),
  then "The database helper did not answer ..."; the row was written anyway, so from then on every reply that holds
  the row (each list of that agent's memories) times out the same way. `RustWorkflowsClient` never settles.
- Tests: `src/main/rust-bridge/qa-workflows-framing.test.ts` (3 `it.fails` before the fixes, plain `it` now and pass; reproduced with the memory
  area, `CODEBOT_RUST_DB_MEMORY=1`, and the 5 s time-out of the test).
- Fix idea: split on "\n" only (as `RustBridgeClient` in client.ts does), or escape U+2028/U+2029 on the Rust side.

### #12 FIXED by QA-WT (high, app-wide; the class of #4): the other JSON-lines readers cut at U+2028/U+2029

- Where (before): node:readline in `src/main/rust-bridge/os.ts` (`RustOsHost`), `remote.ts` (`RustRemoteHost`), `db.ts`
  (the agent database host), `catalog-sync.ts` (worker of the synchronous catalog), `src/backend/acp-sign-in.ts` (ACP
  agent sign-in), `src/main/local-servers/local-servers.ts` (lines of a server on this computer) and
  `src/main/application-services.ts` (`readCommands`, that server's control pipe); also the test helpers
  `test-support/services-probe.ts` and `messaging-probe.ts`. serde_json and JSON.stringify write U+2028/U+2029 raw.
- Scenario: a process command line, a window title, a stored row, a skill folder name, an ACP method name, a server
  name, a member's name or a marketplace listing that holds U+2028 or U+2029.
- Actual: the line is cut and neither half parses. The OS, remote and DB calls never settle; the synchronous catalog
  blocks the main thread until its time-out (60 s in the app); the ACP sign-in fails after its time-out; a server on
  this computer never starts (its 90 s wait runs out); a members update is lost and a marketplace read waits 60 s and
  fails (the child drops a line it cannot parse). Expected: the reply.
- Tests: `src/main/rust-bridge/qa-line-framing.test.ts` runs the real helpers (codebot-os-host, codebot-remote-host,
  codebot-db-host, catalog-probe; 6 failed before the fix), the ACP sign-in with a fake agent, `LocalServers` with a
  fake child (2 failed before the fix: "No reply in 10000 ms"), the control commands (node:readline cuts them, the new
  reader keeps them) and both reader variants.
- Not changed: `agent-database-host.ts` reads stdin only when started without a parent port (e2e scripts);
  `fake-core.mjs` and the `scripts/*` harnesses. Seen in passing, another class: `runProviderProbe` (providers.ts:77)
  and `runClaudeProbe` (claude.ts:44) decode each stdout chunk on its own, so a character cut between chunks becomes
  U+FFFD; neither is called anywhere today.

### #2 FIXED (medium): time zone names V8 accepts

- Where: `schedule.rs:445` `parse_timezone` (`timezone.parse::<Tz>()`: exact case, no offsets, no SystemV, although the
  `case-insensitive` feature is on); `crates/team/src/tz.rs:4` (no offset zones; the fixture `tz-names.json` was recorded
  on node 20, which refused them).
- Expected (Electron 45): "america/new_york", "UTC" in any case, "SystemV/EST5", and offset zones "+01", "+0100",
  "+01:00", "-05:30", "-00:00", "+2359", "\u{2212}01:00" are valid. Rust: "The routine timezone is invalid."; team drops
  a message time zone or answers "Invalid analytics time zone.".
- Tests: `qa_schedule.rs` `time_zone_names_that_v8_accepts`, `crates/team/tests/qa_tz.rs`, 3 `it.fails` in
  `qa-workflows-schedule.test.ts`. Names both refuse ("+24:00", "+1:00", "UTC+1", "Local", "") match.

### #3 FIXED (medium): interval anchors read unlike `Date.parse`

- Where: `schedule.rs:306` `parse_js_date` (ISO only, calendar-checked, trims, no-offset date-time read as UTC).
- Expected (V8): "2026-02-30T00:00:00Z" and "2026-02-30" (rolls to March 2), "Tue, 08 Dec 2026 10:00:00 GMT",
  "12/08/2026", "+002026-12-08T10:00:00Z" are valid anchors; " 2026-12-08T10:00:00Z" is NaN (invalid);
  "2026-12-08T10:00:00" is local time of the computer. Rust: the first five are "The routine schedule is invalid.",
  the leading space is accepted, the last is UTC. Anchors come from the routine tools too (agent input); normalize
  keeps any text that `Date.parse` reads.
- Tests: `qa_schedule.rs` `interval_anchors_read_like_date_parse`, 3 `it.fails` in `qa-workflows-schedule.test.ts`
  (one sets `process.env.TZ = "America/Chicago"`).

### #14 FIXED by QA-WT (medium): Team request bodies with a lone surrogate escape or bytes that are not UTF-8

- Where: `crates/team/src/host.rs` `read_json` and `crates/team/src/api.rs:98` (the axum audit route, not on the app's
  path yet): `serde_json::from_slice`.
- TS `readJson` is `JSON.parse(body.toString("utf8"))`: `"\ud83c"` (what JSON.stringify writes for text cut inside an
  emoji) parses, and bytes that are not UTF-8 read as U+FFFD. Rust refused both with 400 "A valid JSON object is
  required.". Example: a sign-in with the right password and an extra field `"note":"Plan \ud83c"`: TS 200, Rust 400; a
  user name with such an escape: TS "The username or password is incorrect." (and a counted try), Rust the JSON text.
- Tests: `crates/team/tests/qa_codec.rs` `request_bodies_are_read_like_json_parse_of_the_utf8_text`,
  `the_audit_route_reads_its_body_like_json_parse` (both failed before the fix); the HTTP differential (below).

### #7 FIXED (low): empty team file check

- Where: `crates/team/src/store.rs:1483` `is_empty_stored_file` (Rust `trim`).
- Expected (TS `isEmptyStoredFile`): a file of only U+FEFF (and "\u{feff}\r\n", "\0\u{feff}\0") is empty: set aside,
  start unconfigured. Rust: "cannot read ... The file is damaged." and the host does not start. A file of only U+0085:
  TS damaged, Rust sets it aside.
- Test: `qa_host.rs` `a_file_of_only_a_byte_order_mark_is_empty_and_one_of_next_line_is_damaged`.

### #8 FIXED (low): damaged team file message lacks the path

- Where: `store.rs:818,832` `parse_loaded("the team server file", ...)`.
- Expected (TS `parseStoredJson(this.#path, ...)`): "CodeBot cannot read /path/team-server.json. The file is
  damaged." Actual: "CodeBot cannot read the team server file. The file is damaged." (`team:host.open` path).
- Test: `qa_host.rs` `the_damaged_file_message_names_the_file`.

### #5 FIXED (low): error text at the end of the JS date range

- `next_occurrence` for an hourly routine one hour before 8.64e15 ms: TS throws "Invalid time value"
  (`toISOString` of an invalid Date), Rust "The schedule has no occurrence within the next five years.".
- Test: `qa-workflows-schedule.test.ts` "the error text at the end of the date range" (`it.fails`).

### #13 FIXED by QA-WT (low): a byte order mark before a file chunk's transfer id

- Where: `crates/team/src/framing.rs` `decode_file_chunk` (`str::from_utf8`).
- TS `decodeTeamProtocolV2FileChunk` reads the id with `new TextDecoder("utf-8", { fatal: true })`, which drops one
  leading U+FEFF. A chunk whose id bytes are `EF BB BF` "abc": TS transfer "abc", Rust "Invalid Team protocol v2 file
  chunk.". Found by the codec fuzz.
- Tests: `qa_codec.rs` `a_byte_order_mark_before_the_transfer_id_is_dropped_like_text_decoder` (failed before the fix;
  also: a second mark, a mark alone, 128 characters after it, a mark inside), `qa-team-codec-fuzz.test.ts`
  ("encodes and decodes binary file chunks alike", 2 mismatches before the fix).

### #11 ACCEPTED by REV-WT (low; data, not code): the schedule's tz data is newer than the app's

- Where: `crates/workflows/src/zone.rs` (fix of #1) reads the system tz database (this Mac: tzdata 2026f) or the
  jiff-tzdb 1.0.0 copy (2026f, Windows); the app's Electron 45.3 (ICU 78.2) and Node 24.24 have 2026e. On Linux
  the result follows the distribution's tzdata, which can be older than either.
- Scenario: America/Havana. 2026f keeps Cuba on daylight time (-04) from 2026-03-08 to 2027-11-07; 2026e falls
  back to -05 on 2026-11-01. A daily 09:00 routine after 2026-12-09T10:07Z: TS 2026-12-09T14:00Z, Rust 13:00Z, so
  CODEBOT_RUST_WORKFLOWS on and off run it an hour apart (Rust has the newer rule). Every other zone of the
  2025-2031 table matches.
- Tests: `qa_schedule.rs` `havana_daily_routine_like_electron_45` (ignored) and
  `schedule_zone_offsets_match_v8_2025_to_2031` (all other zones, through `Zone`; passes);
  `qa-workflows-schedule.test.ts` "Havana daily routines after 2026-11-01" (`it.fails`; March passes).
- Options: accept (document that Rust follows the OS), or pin one tzdata version for both sides.
- Resolved 2026-12-15: the schedule uses the newest data on every platform (on macOS the system copy, or the copy
  bundled with the app when it is newer), and `havana_daily_routine_follows_current_tz_data` (not ignored) pins
  13:00Z. The TS `it.fails` test stays as the record of the old Electron data.

## Fixes (REV-WT, 2026-12-09)

The marks are gone from the tests of every fixed bug (Rust `#[ignore]`, vitest `it.fails`); the tests pass.

- #1: the schedule no longer uses chrono-tz. `crates/workflows/src/zone.rs` resolves a name the V8 way and takes the
  rules from jiff (the system tz database on macOS and Linux, jiff's bundled 2026f copy on Windows). schedule.rs,
  local_time.rs and `jsdate` use it. `chrono_tz_offsets_match_v8_2025_to_2031` stays ignored: it checks the chrono-tz
  crate, which no product code uses now. Its replacement, `crates/workflows/tests/zone.rs`
  `offsets_match_v8_2025_to_2031`, replays the same `tests/qa/tz-offsets.json` through `Zone` and passes. This Mac has
  tzdata 2026f, one release newer than the recording: Cuba stays on daylight time (-04) through the winter of 2026-27
  there, so America/Havana differs from V8 (2026e) from 2026-11-01 to 2027-03-14 and Rust follows the newer rule. The
  test accepts either offset in that window.
- #2: `zone.rs` holds the V8 name list (`crates/workflows/data/v8-time-zones.txt`, 638 names with their canonical
  form, recorded from Electron 45 by `tests/ts/record-zone-names.cjs`), the ICU-only names (ACT, AET, US/Pacific-New,
  ...), the 13 SystemV zones with their POSIX rules, and the ECMA-402 offset zones (also with U+2212). Team `tz.rs`
  uses the same code (`codebot-team` depends on `codebot-workflows` now). `tz-names.json` was re-recorded with
  Electron (1874 names). One difference to note: Electron 45 accepts `Factory` and node 24 refuses it; both sides here
  refuse it (`zone::REFUSED`), as `time_zone_names_both_refuse` expects.
- #3: `parse_js_date` is `jsdate::parse_local`: the full V8 `Date.parse` (ISO first, then the legacy parser), local
  time through the computer's zone with ICU's rule for gaps and repeats, the +10 day check, TimeClip.
- #4: `workflows-probe` writes U+2028 and U+2029 as `\u2028` and `\u2029`, and `RustWorkflowsClient` ends lines at
  "\n" only. The `db-sync.ts` part belongs to the DB stream.
- #5: `zoned_parts` throws "Invalid time value" past 8.64e15, like `toISOString`.
- #6: one `js_trim` (`codebot_team::js`) in `auth.rs` (the limit key), `host.rs` (`string_field`, headers),
  `support.rs`, `store.rs`; `project.rs` and `nodes.rs` use `graph::js_trim`.
- #7: `is_empty_stored_file` uses `js_trim`. #8: the message names the file (`StoreIo::describe`).
- #10: `unquote` slices only after both ends are known one-byte quotes. The probe also answers a panic with -32603
  "The endpoint panicked." instead of exiting.
- #9 (services, TypeScript) was routed to SVC2 in `integration-health.md`. SVC2 fixed it: `hasPlainFolders` in
  `skill-marketplace-service.ts` refuses the entry in install (a replaced entry), uninstall and enable/disable before
  any change, with the Rust text. `qa-services-skill-paths.test.ts` has no `it.fails` now.

Vitest after the fixes (`qa-workflows-*.test.ts`, probe rebuilt): every `it.fails` of #1, #2, #3, #5, #10 and the
workflows part of #4 is `it` now and passes; the fuzz count of #10 is 0 (`toBe(0)`, as the comment there asked).
QA-WT's follow-up on the three items REV-WT left (the list below is REV-WT's note):
- the local-time anchor test now starts its own probe with `TZ=America/Chicago` and is a plain `it` (passes);
- America/Havana left the "matching" zones: it is finding #11 (above); `qa_schedule.rs` no longer uses chrono-tz
  (`chrono_tz_offsets_match_v8_2025_to_2031` became `schedule_zone_offsets_match_v8_2025_to_2031`, through `Zone`, all
  zones but Havana), so nothing needs the chrono-tz dev-dependency (REV-WT removed it, below);
- the two memory tests are plain `it` since REV-BD's `db-sync.ts` fix and pass (vitest run of 19:18).

REV-WT's reply (18:59): all three are settled. The local-time test passes with its own probe; the memory tests pass
since REV-BD's `db-sync.ts` fix. The chrono and chrono-tz dev-dependencies are gone from
`crates/workflows/Cargo.toml` (no test uses them). #11 is intended behaviour, confirmed by the coordinator: Rust
follows the computer's tz data (it is the newer, real rule; the Tauri app has no V8 copy to match), and the TS side
gets the same rule with the next Electron that ships 2026f. The ignored Rust test and the `it.fails` stay as the
record of the difference (`p4-workflows.md`).

## Fixes by QA-WT (2026-12-09, at the coordinator's request)

- #12: `src/main/rust-bridge/json-lines.ts`: `onJsonLines(stream, onLine)` ends lines at the "\n" byte only (never part
  of a UTF-8 sequence), drops a trailing "\r", passes on the rest when the stream ends (as readline does), reads a
  stream that gives strings as their UTF-8 bytes, and returns the function that stops reading.
  `JSON_LINES_WORKER_SOURCE` is the same function as source text for the catalog worker. Users: os.ts:83, remote.ts:183,
  db.ts:44, catalog-sync.ts:40 (worker), acp-sign-in.ts:168, local-servers.ts:667, application-services.ts:4174,
  test-support/services-probe.ts:39, test-support/messaging-probe.ts:38, and browser.ts:484, which had its own copy of
  the same loop (REV-BD) and uses the shared one now. db-sync.ts (bytes in a worker) and workflows.ts (a StringDecoder)
  keep their own readers, which also end lines at "\n" only.
- #13: `decode_file_chunk` drops one leading U+FEFF after the UTF-8 check; the id checks run on the rest.
- #14: `read_json` (host.rs) and the audit route (api.rs) read the body with `codebot_line_json::parse_value` (the
  shared reader of JSON written by JS: lone surrogate escapes and bytes that are not UTF-8 become U+FFFD, the nearest
  Rust string); `codebot-team` depends on `codebot-line-json` now.

## Judged solid (tests pass)

- DST logic of the schedule: daily, hourly, every-n, custom cron, once and collapse across spring/fall changes in 13
  zones (New York, London, Berlin, Lord Howe, Chatham, St Johns, Kathmandu, Santiago, Beirut, Troll, Apia, Asuncion,
  Tehran), all equal to TS; Havana equal up to 2026-11-01 (#11 after that). Zone offsets of all 418 zones from 2025 to
  2031 through `zone.rs` equal V8 except Havana (#11).
- Cron parsing and all error texts; schedule shapes and their texts; validate vs stored validation; normalize.
- Team: sign-in limit after ASCII trim and lower case; `jsdate::parse` validity equals Electron 45 V8 on all 18,756
  fixture texts; tz names in any case and SystemV links.
- Services: local skill IDs (`LOCAL_ID`) refuse traversal and odd forms for revisions, bundle and withdraw; lock
  entries with traversal slugs are refused by uninstall and set_enabled, the lock and outside folders stay.
- Project rules: the project service port uses `js_trim`; `folder_inside` equals `folderInside`.
- Answers, templates and checks (`qa-workflows-answers.test.ts`, TS on V8 vs the probe): 1,600 seeded random
  specs, checks, templates and template-name calls over an alphabet of JS/Rust white-space and case-fold specials
  (ſ, K U+212A, İ, ı, ß, ẞ, Σ/ς, ﬀ, U+0085, U+FEFF, U+2028, astral), 222 check/answer pairs and 30 reply readings:
  all equal since the fix of #10 (before it, 50 comparisons stopped the probe). A second replay found no other panic
  site.
- Routine scheduler and timer (`scheduler.rs`, `timer.rs`, `routines.rs`), read against `routine-scheduler.ts`
  `processDue` and `routine-timer.ts`: same step order (re-read, once, collapse, live run before usage limit, skip
  texts equal to the i18n source), same failure codes and `stateChanged` set. Two deviations are deliberate and
  documented in the code (`earliest_due` compares parsed times, so a year past 9999 no longer starves the other
  sources; an unparseable due text keeps the 2 s re-fire gap instead of firing every millisecond). Restart
  recovery is the collapse of missed occurrences, which the schedule differential covers.
- Team HTTP with CODEBOT_RUST_TEAM off vs on (`qa-team-http.test.ts`): the real `TeamApiServer` over HTTP, two servers
  from one team file; the on server sends the routes the Rust host serves to a real codebot-core (`team:host.handle`),
  as the app does. 203 steps, run twice: without the control plane callbacks (Rust changes members itself) and with
  them (Rust hands those requests back to TypeScript). Covered: compatibility and identity (protocol headers,
  challenges, bad escapes, dot segments, encoded paths, HEAD, POST), invitation preview, join and sign-in errors (body
  shapes, BOM, bytes that are not UTF-8, lone surrogate escapes, 1e400, duplicate keys, text/plain, user names of 32 and
  33 emoji, passwords of 128 and 129 emoji, a body over 1 MiB), the sign-in limit (5 tries, then 429; capitals and
  spaces), JS trim and case rules around user names (BOM, NEL, LS, NBSP, ideographic space, ZWSP, MVS), and as owner
  and member: me (protocols 7, 8, none), members, sessions, invites, presence, logo, events over HTTP, remote access
  checks, invite creation (11 shapes), member changes (19 PATCH paths and bodies: bad escapes, an encoded slash and
  surrogate, 32 emoji, 257 letters, a trailing slash), revokes, password change, disable, enable, delete, leave,
  authorization header forms, logout. Status, headers (all but date, connection, keep-alive, content-length,
  transfer-encoding) and bodies are equal after the fix of #14, but for one accepted difference that the test pins
  (`accepted`): a request body nested deeper than 128 levels. serde_json stops there (its guard against stack
  overflow), JSON.parse reads any depth: for a sign-in with such an extra field TS answers 400 "The username or password
  is incorrect." and counts a try, Rust 400 "A valid JSON object is required.". No client writes such a body. 1e400
  gets the same answer anywhere in a body (the TS request codec refuses a number that is not finite in any field). A
  body over 1 MiB gets a 413 or a closed connection on either side: both paths run the same TS code (`readBodyWithin`,
  whose early return destroys the request, so the 413 arrives only when the whole body was in already); the test counts
  the two as one outcome.
- Team codecs on random inputs (`qa-team-codec-fuzz.test.ts`, TypeScript vs `team-probe`, seeded mutations of the
  recorded fixtures, number forms such as 1.0, 1e0 and 10e-1, 600 cases per method and form, 1,200 for frame
  encoding): host support v1, provider-aware, v9, v10 and expanded; WebRTC frame decoding (rpc, auth, event, file) and
  encoding (exact text); WebSocket client events in wire and current form; protocol and capability headers; bearer
  tokens; protocol negotiation and capability lists; binary file chunks. All equal after the fix of #13. Rules of the
  comparison: lone surrogates are skipped (serde_json cannot hold them; #14 covers them where it matters); a JSON
  syntax error is one class (V8, serde_json and Bun, which recorded the fixtures, word it differently, and the callers
  replace it with their own text); the client-event encoders are compared on decoded events (TS `JSON.stringify`s what
  it is given, its type admits only events, and every caller passes a decoded or built one).
- Line framing: every reader of a Rust sidecar's, an ACP agent's or a child app's JSON lines on an app path ends lines
  at "\n" only now (#12 and the readers it lists; `client.ts`, `providers.ts` and `workflows.ts` use a decoder and
  "\n").

## Not covered

- `missedOccurrences` counts on random long gaps (TS keeps it private in `routine-store.ts`; covered only by
  `tests/fixtures/routines.json`).
- Team transport beyond HTTP: the WebSocket event stream (`/v1/events` answers 426 over HTTP on both sides), the WebRTC
  data channel end to end, the side-protocol routes (channels, agent tasks, ...), file transfers, and the routes that
  need the agent, mailbox and browser services (fakes in the HTTP test). The control-pipe reader of a server on this
  computer (`readCommands`, application-services.ts) is covered by its mechanism (the reader and the commands), not
  end to end.
- Revision conflicts: the stores that decide them (agent memory, CRM, access stores) belong to the DB stream; the team
  codecs only carry `revision`.
