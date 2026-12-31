import { expect, it } from "vitest";

import { parseLivePageState } from "./ipc-live-pages";

const state = { path: "/Plan.live", name: "Plan", kind: "doc", phase: "live", canEdit: true };

it("says that changes stay on this computer only when the app says so", () => {
  expect(parseLivePageState(state)).toEqual(state);
  expect(parseLivePageState({ ...state, keptChanges: true })).toEqual({ ...state, keptChanges: true });
  expect(parseLivePageState({ ...state, keptChanges: "yes" })).toEqual(state);
});
