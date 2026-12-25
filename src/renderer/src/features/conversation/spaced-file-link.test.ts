import { fileReferenceBadge } from "@codebot/brand/file-reference";
import { markdownPreviewText } from "@codebot/contracts/markdown-preview-text";
import { spacedFileLink } from "@codebot/contracts/spaced-file-link";
import { describe, expect, it } from "vitest";

describe("a link to a file in a folder with a space in its name", () => {
  it.each([
    ["[rules](/Users/me/My Work/RULES.md) next", "[rules](</Users/me/My Work/RULES.md>)"],
    ["[rules](/Users/me/My Work/RULES.md:12)", "[rules](</Users/me/My Work/RULES.md:12>)"],
    ["[work](~/My Work/)", "[work](<~/My Work/>)"],
    ["[url](file:///Users/me/My Work/a.md)", "[url](<file:///Users/me/My Work/a.md>)"],
    ["[report](My report/file.pdf)", "[report](<My report/file.pdf>)"],
    ["[line](My report/file.ts#L4-L9)", "[line](<My report/file.ts#L4-L9>)"],
    ["![chart](/Users/me/My Work/chart.png)", "![chart](</Users/me/My Work/chart.png>)"],
    ["[a (1).md](/Users/me/My folder (1)/a (1).md) (more)", "[a (1).md](</Users/me/My folder (1)/a (1).md>)"],
    ['[rules](/Users/me/My Work/RULES.md "The rules")', '[rules](</Users/me/My Work/RULES.md> "The rules")'],
  ])("reads %s", (source, written) => {
    expect(spacedFileLink(source)?.written).toBe(written);
  });

  it.each([
    "[rules](/Users/me/Work/RULES.md)",
    '[rules](/Users/me/Work/RULES.md "The rules")',
    "[see](the note below)",
    "[site](https://example.com/a b.html)",
    "[send](mailto:a@example.com now.txt)",
    "handlers[name](event, this.value)",
    "[rules](/Users/me/My\nWork/RULES.md)",
    "[rules](</Users/me/My Work/RULES.md>)",
    "[rules](/Users/me/My Work/RULES.md",
    "[rules] (/Users/me/My Work/RULES.md)",
  ])("leaves %s as it is", (source) => {
    expect(spacedFileLink(source.slice(source.indexOf("[")))).toBeNull();
  });

  it("shows only the name in a preview", () => {
    expect(markdownPreviewText("See [the rules](/Users/me/My Work/RULES.md) first.")).toBe("See the rules first.");
  });

  it("keeps the type of a file with a line number", () => {
    expect(["a.ts:12", "a.ts:12:4", "a.ts#L4-L9", "a.ts"].map(fileReferenceBadge)).toEqual(["TS", "TS", "TS", "TS"]);
  });

  it("stops at a limit in a long line", () => {
    expect(spacedFileLink(`[a](/x y/${"b".repeat(5_000)}.md)`)).toBeNull();
    expect(spacedFileLink("[".repeat(5_000))).toBeNull();
  });
});
