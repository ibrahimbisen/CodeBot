import { Tokenizer, type Tokens } from "marked";

const LABEL_LIMIT = 1_000;
const TARGET_LIMIT = 1_024;
const TITLE = /[ \t]("[^"]*")$/u;
const ABSOLUTE_TARGET = /^(?:~[/\\]|[/\\](?![/\\])|[A-Za-z]:[/\\]|file:\/\/)/u;
const RELATIVE_TARGET =
  /^(?![A-Za-z][A-Za-z\d+.-]*:|#|[/\\])[^,;=]*(?:\.[A-Za-z][A-Za-z\d]{0,9}(?:(?::\d+){1,2}|#L\d[\dCL-]*)?|[/\\])$/u;

export interface SpacedFileLink {
  raw: string;
  written: string;
}

function closingIndex(source: string, start: number, pair: string, refused: string, limit: number): number {
  let depth = 0;
  const end = Math.min(source.length, start + limit);
  for (let index = start; index < end; index += 1) {
    const character = source[index] ?? "";
    if (refused.includes(character)) return -1;
    if (character === "\\") {
      if (!refused.includes(source[index + 1] ?? "\n")) index += 1;
    } else if (character === pair[0]) depth += 1;
    else if (character === pair[1]) {
      depth -= 1;
      if (depth === 0) return index;
    }
  }
  return -1;
}

export function spacedFileLink(source: string): SpacedFileLink | null {
  const labelStart = source.startsWith("!") ? 1 : 0;
  if (source[labelStart] !== "[") return null;
  const labelEnd = closingIndex(source, labelStart, "[]", "\r\n", LABEL_LIMIT);
  if (labelEnd < 0 || source[labelEnd + 1] !== "(") return null;
  const targetEnd = closingIndex(source, labelEnd + 1, "()", "\r\n<>", TARGET_LIMIT);
  if (targetEnd < 0) return null;
  const inside = source.slice(labelEnd + 2, targetEnd).trim();
  const title = TITLE.exec(inside);
  const target = title ? inside.slice(0, title.index).trim() : inside;
  if (!/[ \t]/u.test(target) || target.includes('"')) return null;
  if (!ABSOLUTE_TARGET.test(target) && !RELATIVE_TARGET.test(target)) return null;
  return {
    raw: source.slice(0, targetEnd + 1),
    written: `${source.slice(0, labelEnd + 1)}(<${target}>${title ? ` ${title[1]}` : ""})`,
  };
}

export function spacedFileLinkToken(this: Tokenizer, source: string): Tokens.Link | Tokens.Image | undefined | false {
  const spaced = spacedFileLink(source);
  if (!spaced) return false;
  const token = Tokenizer.prototype.link.call(this, spaced.written);
  return token ? { ...token, raw: spaced.raw } : false;
}
