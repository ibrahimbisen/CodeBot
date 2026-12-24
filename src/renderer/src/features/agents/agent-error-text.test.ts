import { sourceText } from "@codebot/i18n/source";
import { describe, expect, it } from "vitest";
import { isCloudFilesError, isQuietNote, isRetryNotice, readableAgentError } from "./agent-error-text";

const names = ".claude/settings.json, ~/Desktop/Work/.claude/settings.local.json, .claude/rules/a.md, 2 more";
const needed = sourceText("error.provider.claudeCloudFiles", { files: "5 setup files", names });
const downloading = sourceText("status.provider.claudeCloudFilesDownloading", { files: "2 setup files" });
const skipped = sourceText("status.provider.claudeCloudFilesSkipped", {
  files: "1 setup file",
  names: ".claude/agents/a.md",
});

describe("cloud file texts", () => {
  it("shows the text with the file names", () => {
    for (const text of [needed, downloading, skipped]) expect(readableAgentError(text)).toBe(text);
  });

  it("offers a new try only for the refused start", () => {
    expect([needed, downloading, skipped].map(isCloudFilesError)).toEqual([true, false, false]);
    expect(isCloudFilesError(null)).toBe(false);
  });

  it("shows the download and the skipped files as notes, and only the download ends with the answer", () => {
    expect([needed, downloading, skipped].map(isQuietNote)).toEqual([false, true, true]);
    expect([needed, downloading, skipped].map(isRetryNotice)).toEqual([false, true, false]);
  });
});
