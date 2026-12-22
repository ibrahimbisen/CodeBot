import { serializeAttachmentReference } from "@codebot/contracts/attachment-references";
import { expect, test } from "vitest";
import { selectionAfterRewrite } from "../../../../../packages/ui/src/features/conversation/composer-dom";
import { insertFileReferences } from "./composer-draft";

const chip = serializeAttachmentReference("image.png", "one");
const second = serializeAttachmentReference("image-2.png", "two");
const caret = (offset: number) => ({ anchor: offset, focus: offset });
const after = (before: string, next: string, offset: number, pasted = false) =>
  selectionAfterRewrite(before.split(""), next.split(""), caret(offset), pasted).focus;

test("a write from outside keeps the caret or puts it at the end, never at the start", () => {
  expect(after("", "draft", 0)).toBe(5);
  expect(after("abc", "other text", 0)).toBe(10);
  expect(after("draft text", "draft text more", 8)).toBe(8);
  expect(after("hello", "hello world", 5)).toBe(11);
  expect(after("abcd", "zz abcd", 2)).toBe(5);
});

test("a paste at the caret or over the selection leaves the caret after it", () => {
  expect(after("abcd", "ab # cd", 2, true)).toBe(5);
  expect(selectionAfterRewrite([..."abcd"], [..."a#d"], { anchor: 1, focus: 3 }, true)).toEqual(caret(2));
});

test("files go where they were pasted, before the text typed while they were saved", () => {
  const at = { before: "abcd", selection: { start: 2, end: 2 } };
  expect(insertFileReferences("abXYcd", chip, at).value).toBe(`ab ${chip} XYcd`);
  expect(insertFileReferences(`ab ${chip} cd`, second, at).value).toBe(`ab ${chip} ${second} cd`);
  expect(insertFileReferences("new abcd", chip, at).value).toBe(`new abcd ${chip}`);
});
