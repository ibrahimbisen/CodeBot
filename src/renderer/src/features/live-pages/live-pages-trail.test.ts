import type { LivePage } from "@codebot/contracts/ipc";
import { expect, it } from "vitest";
import { createLivePagesTrail, type LivePagesStep, nearestFolder } from "./live-pages-trail";

const step = (folder: string | null, lineage: string[] = folder ? [folder] : [], page: LivePage | null = null) =>
  ({ folder, lineage, page, search: "", scroll: 0 }) satisfies LivePagesStep;
const same = (a: LivePagesStep, b: LivePagesStep) => a.folder === b.folder && a.page?.path === b.page?.path;
const page: LivePage = {
  path: "/a.live",
  fileId: "a",
  name: "a",
  ownerId: "alex",
  ownerName: "Alex",
  mine: true,
  canEdit: true,
  modifiedAt: 0,
  version: "a",
};

it("goes one step up at a time: page, folder, parent folder, list, and forward the other way", () => {
  const trail = createLivePagesTrail(step(null), same);
  trail.push(step("outer"));
  trail.push(step("inner", ["inner", "outer"]));
  trail.push(step("inner", ["inner", "outer"], page));
  expect(trail.move(-1)?.page).toBeNull();
  expect(trail.current().folder).toBe("inner");
  expect(trail.current().folder).toBe("inner");
  expect(trail.move(-1)?.folder).toBe("outer");
  expect(trail.move(-1)?.folder).toBeNull();
  expect(trail.peek(-1)).toBeUndefined();
  expect(trail.move(1)?.folder).toBe("outer");
  expect(trail.move(1)?.folder).toBe("inner");
  expect(trail.move(1)?.page?.path).toBe("/a.live");
  expect(trail.peek(1)).toBeUndefined();
});

it("keeps the search text and scroll of the step that was left", () => {
  const trail = createLivePagesTrail(step(null), same);
  trail.update({ search: "sales", scroll: 240 });
  trail.push(step(null, [], page));
  expect(trail.move(-1)).toMatchObject({ search: "sales", scroll: 240 });
});

it("drops the forward steps after a new step", () => {
  const trail = createLivePagesTrail(step(null), same);
  trail.push(step("a"));
  trail.move(-1);
  trail.push(step("b"));
  expect(trail.peek(1)).toBeUndefined();
  expect(trail.peek(-1)?.folder).toBeNull();
});

it("skips steps that look the same, for example after a folder was deleted", () => {
  const trail = createLivePagesTrail(
    step(null),
    (a, b) => nearestFolder(a, () => false) === nearestFolder(b, () => false),
  );
  trail.push(step("gone"));
  trail.push(step("gone2"));
  expect(trail.peek(-1)).toBeUndefined();
});

it("finds the nearest folder that still exists", () => {
  const inner = step("inner", ["inner", "outer"]);
  expect(nearestFolder(inner, () => true)).toBe("inner");
  expect(nearestFolder(inner, (id) => id === "outer")).toBe("outer");
  expect(nearestFolder(inner, () => false)).toBeNull();
});
