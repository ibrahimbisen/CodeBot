import { describe, expect, it } from "vitest";
import { outputPathProblem } from "../../../../../packages/ui/src/features/workflows/workflow-output-path";

describe("outputPathProblem", () => {
  it("accepts home, disk, iCloud and Cloud Sync paths", () => {
    for (const path of [
      "",
      "~/notes/out.txt",
      "~/Documents/",
      "/Users/me/notes/out.txt",
      "/Volumes/Backup/out.txt",
      "~/Library/Mobile Documents/com~apple~CloudDocs/out.txt",
      "~/Library/CloudStorage/Dropbox/out.txt",
    ])
      expect(outputPathProblem(path), path).toBeUndefined();
  });

  it("names why a path is refused", () => {
    expect(outputPathProblem("out.txt")).toBe("relative");
    expect(outputPathProblem("~/a/../b")).toBe("parent");
    expect(outputPathProblem("~/.zshrc")).toBe("dot");
    expect(outputPathProblem("~/Apps/My.app/x")).toBe("app");
    expect(outputPathProblem("~/Library/LaunchAgents/x.plist")).toBe("library");
    expect(outputPathProblem("/Users/me/Library/Preferences/x")).toBe("library");
    expect(outputPathProblem("/tmp/out.txt")).toBe("outside");
    expect(outputPathProblem("/etc/hosts")).toBe("outside");
  });
});
