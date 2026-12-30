import { render } from "@solidjs/testing-library";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ServerSharingNotice } from "./features/servers/ServerSharingNotice";
import { pollWhileVisible } from "./poll-while-visible";

let hidden = false;

function setHidden(next: boolean): void {
  hidden = next;
  document.dispatchEvent(new Event("visibilitychange"));
}

beforeEach(() => {
  hidden = false;
  vi.useFakeTimers();
  vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("asks nothing while the window is hidden and once when it is shown again", () => {
  const ask = vi.fn();
  const stop = pollWhileVisible(ask, 20_000);
  vi.advanceTimersByTime(60_000);
  expect(ask).toHaveBeenCalledTimes(3);
  setHidden(true);
  vi.advanceTimersByTime(3_600_000);
  expect(ask).toHaveBeenCalledTimes(3);
  setHidden(false);
  expect(ask).toHaveBeenCalledTimes(4);
  setHidden(true);
  setHidden(false);
  expect(ask).toHaveBeenCalledTimes(4);
  stop();
  setHidden(true);
  setHidden(false);
  vi.advanceTimersByTime(60_000);
  expect(ask).toHaveBeenCalledTimes(4);
});

it("a sharing notice in a hidden window sends no requests", async () => {
  const getOverview = vi.fn(async () => ({ members: [] }));
  vi.stubGlobal("codebot", { hostBorrow: { getOverview } });
  const view = render(() => <ServerSharingNotice serverId="server-1" onOpen={() => undefined} />);
  await vi.advanceTimersByTimeAsync(20_000);
  const shown = getOverview.mock.calls.length;
  expect(shown).toBeGreaterThan(0);
  setHidden(true);
  await vi.advanceTimersByTimeAsync(3_600_000);
  expect(getOverview).toHaveBeenCalledTimes(shown);
  view.unmount();
  vi.unstubAllGlobals();
});
