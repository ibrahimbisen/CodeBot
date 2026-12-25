import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

const styles = join(__dirname, "../../../../../packages/ui/src/features/conversation/styles");
const read = (file: string) => readFileSync(join(styles, file), "utf8");
const bubble = read("messages.css");
const textColours = [...bubble.matchAll(/(--codebot-[\w-]+): var\(--message-solid-text\);/gu)].map((match) => match[1]);

describe("the marked words of a message", () => {
  it.each([
    ["header-layout.css", "codebot-chat-search-current"],
    ["message-content.css", "codebot-quote-target"],
  ])("%s %s keeps a colour of its own in a coloured bubble", (file, name) => {
    const css = read(file);
    const start = css.indexOf(`::highlight(${name}) {`);
    const background = /background:\s*var\((--[\w-]+)/u.exec(css.slice(start, css.indexOf("}", start)))?.[1];
    expect(textColours).toContain("--codebot-warning");
    expect(background).toBeDefined();
    expect(textColours).not.toContain(background);
    expect(bubble).toContain(`${background}: var(--codebot-`);
  });
});
