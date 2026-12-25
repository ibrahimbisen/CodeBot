import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { WhatsNewRelease } from "@codebot/ui/features/updates/whats-new";
import { describe, expect, it } from "vitest";
import { mergeEntries, missingReleases, noteProblems, releaseEntry } from "./whats-new";

const NOTES_FILE = join(import.meta.dirname, "../../src/renderer/src/features/updates/whats-new-releases.json");

function entryOf(version: string): WhatsNewRelease {
  return { version, date: "2026-12-24", notices: [], groups: [{ type: "fixed", items: [`Fix of ${version}.`] }] };
}

describe("release notes for What's new", () => {
  it("puts each item in the group of its label", () => {
    const entry = releaseEntry(
      "0.81.36",
      "2026-12-24",
      [
        "New: the whiteboard has a new look. Your boards open as before.",
        "",
        "Also new:",
        "",
        "- The usage pop-up has two columns.",
        "- Unread chats are easier to see.",
        "",
        "Improved:",
        "- The app starts faster.",
        "",
        "**Fixed**",
        "- `Copy` and **paste** work each time.",
        "",
        "Update CodeBot on your other computers too.",
        "",
        "Linux: AppImage (updates in the app) or .deb.",
        "",
        "Windows: the installer is not code-signed yet. If SmartScreen warns, choose More info > Run anyway.",
        "",
        "**Full Changelog**: https://github.com/ibrahimbisen/CodeBot/compare/v0.81.35...v0.81.36",
      ].join("\n"),
    );
    expect(entry).toEqual({
      version: "0.81.36",
      date: "2026-12-24",
      notices: ["Update CodeBot on your other computers too."],
      groups: [
        {
          type: "added",
          items: [
            "The whiteboard has a new look. Your boards open as before.",
            "The usage pop-up has two columns.",
            "Unread chats are easier to see.",
          ],
        },
        { type: "changed", items: ["The app starts faster."] },
        { type: "fixed", items: ["Copy and paste work each time."] },
      ],
    });
  });

  it("reads bold titles, topics and lines about one system", () => {
    const entry = releaseEntry(
      "0.81.8",
      "2026-12-20",
      [
        "## What is new in CodeBot v0.81.8 (Mac)",
        "",
        "- **Long chats open at the right place.** A long chat opens at the first new message",
        "  and stays there.",
        "- Windows: dev servers start again.",
        "",
        "Notifications:",
        "- No more double notifications.",
        "",
        "After the update:",
        "- Press Update at the PC one last time.",
      ].join("\n"),
    );
    expect(entry.groups).toEqual([
      {
        type: "changed",
        items: [
          "Long chats open at the right place. A long chat opens at the first new message and stays there.",
          "Windows: dev servers start again.",
          "No more double notifications.",
        ],
      },
    ]);
    expect(entry.notices).toEqual(["Press Update at the PC one last time."]);
  });

  it("refuses notes that say nothing", () => {
    const generated = [
      "## What's Changed",
      "* Repair the build by @someone in https://github.com/ibrahimbisen/CodeBot/pull/1",
      "",
      "**Full Changelog**: https://github.com/ibrahimbisen/CodeBot/compare/v0.81.1...v0.81.2",
    ].join("\n");
    expect(noteProblems("")).toHaveLength(1);
    expect(noteProblems(generated)).toHaveLength(1);
    expect(noteProblems("New:\n- TODO")).toEqual(["This item is not written yet: TODO"]);
    expect(noteProblems("New:\n- A Checker keeps an agent at work.")).toEqual([]);
  });

  it("adds the published versions that the app does not know", () => {
    const bundled = [entryOf("0.81.36"), entryOf("0.80.353")];
    const published = [
      { tag: "v0.81.39", date: "2026-12-27", text: "- Too new." },
      { tag: "v0.81.38", date: "2026-12-26", text: "Fixed:\n- The clock is right." },
      { tag: "v0.81.37", date: "2026-12-25", text: "**Full Changelog**: https://github.com/x/y" },
      { tag: "v0.81.36", date: "2026-12-24", text: "- Already there." },
      { tag: "v0.80.12", date: "2026-12-03", text: "- Part of the entry of 0.80.353." },
      { tag: "nightly", date: "2026-12-26", text: "- No version." },
    ];
    const missing = missingReleases(bundled, published, "0.81.38");
    expect(missing).toEqual([
      {
        version: "0.81.38",
        date: "2026-12-26",
        notices: [],
        groups: [{ type: "fixed", items: ["The clock is right."] }],
      },
    ]);
    expect(mergeEntries(bundled, missing).map((entry) => entry.version)).toEqual(["0.81.38", "0.81.36", "0.80.353"]);
  });

  it("lets a new text replace the entry of the same version", () => {
    const merged = mergeEntries([entryOf("0.81.36")], [releaseEntry("0.81.36", "2026-12-25", "New:\n- A new text.")]);
    expect(merged).toEqual([
      {
        version: "0.81.36",
        date: "2026-12-25",
        notices: [],
        groups: [{ type: "added", items: ["A new text."] }],
      },
    ]);
  });

  it("has entries in order, each with something to show", () => {
    const entries: WhatsNewRelease[] = JSON.parse(readFileSync(NOTES_FILE, "utf8"));
    expect(mergeEntries(entries, []).map((entry) => entry.version)).toEqual(entries.map((entry) => entry.version));
    for (const entry of entries) {
      expect(entry.date, entry.version).toMatch(/^\d{4}-\d{2}-\d{2}$/u);
      expect([...entry.notices, ...entry.groups.flatMap((group) => group.items)], entry.version).not.toEqual([]);
    }
  });
});
