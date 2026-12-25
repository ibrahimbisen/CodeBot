import { describe, expect, it } from "vitest";
import { attachmentBytes, importRefusal } from "./attachment-limits";

const file = (name: string, megabytes: number) => ({
  name,
  file: Object.defineProperty(new File([], name), "size", { value: megabytes * 1024 * 1024 }),
});

describe("the limits of the files that a person attaches", () => {
  it("refuses files before their content is read", () => {
    expect(importRefusal([file("a.bin", 100), file("b.bin", 100), file("c.bin", 50)])).toBeNull();
    expect(importRefusal([file("a.bin", 1), file("movie.mov", 101)])).toBe(
      "movie.mov is larger than the 100 MB limit.",
    );
    expect(importRefusal([file("a.bin", 100), file("b.bin", 100), file("c.bin", 51)])).toBe(
      "Attachments exceed the 250 MB total limit.",
    );
    expect(importRefusal(Array.from({ length: 11 }, () => file("a.bin", 0)))).toBe("Choose at most 10 files.");
  });
});

describe("the content of a file that a person attaches", () => {
  it("says when the file is gone", async () => {
    expect(await attachmentBytes(new File(["ab"], "a.txt"))).toEqual(new Uint8Array([97, 98]));
    const gone = Object.assign(new File([], "gone.txt"), {
      arrayBuffer: () => Promise.reject(new DOMException("The object can not be found here.", "NotFoundError")),
    });
    await expect(attachmentBytes(gone)).rejects.toThrow("This file is no longer available.");
  });
});
