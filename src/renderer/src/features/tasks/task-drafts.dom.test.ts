import type { DraftAttachment } from "@codebot/contracts/ipc";
import { flush } from "solid-js";
import { describe, expect, it } from "vitest";
import { createTaskDrafts, START_DRAFT } from "./task-drafts";

const file = (id: string): DraftAttachment => ({
  id,
  name: `${id}.txt`,
  size: 1,
  kind: "file",
  mimeType: "text/plain",
  previewKind: "none",
  previewUrl: null,
});

describe("half-written tasks", () => {
  it("stay apart for each server and each task", () => {
    const drafts = createTaskDrafts();
    drafts.setText("local", START_DRAFT, "Plan the trip");
    drafts.setText("local", "t1", "And the hotel");
    drafts.setText("studio", START_DRAFT, "Fix the build");
    flush();
    expect(drafts.text("local", START_DRAFT)).toBe("Plan the trip");
    expect(drafts.text("local", "t1")).toBe("And the hotel");
    expect(drafts.text("studio", START_DRAFT)).toBe("Fix the build");
    expect(drafts.text("studio", "t1")).toBe("");
  });

  it("come back in front of newer text when a start fails", () => {
    const drafts = createTaskDrafts();
    drafts.setText("local", START_DRAFT, "Second");
    drafts.addFiles("local", START_DRAFT, [file("b")]);
    drafts.putBack("local", START_DRAFT, "First", [file("a")]);
    flush();
    expect(drafts.text("local", START_DRAFT)).toBe("First\nSecond");
    expect(drafts.files("local", START_DRAFT).map((item) => item.id)).toEqual(["a", "b"]);
    drafts.removeFiles("local", START_DRAFT, new Set(["a"]));
    flush();
    expect(drafts.files("local", START_DRAFT).map((item) => item.id)).toEqual(["b"]);
  });
});
