import { SlidingTabs } from "@codebot/ui";
import { render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { expect, it, vi } from "vitest";

it("does not move the page when tabs with a later choice show for the first time", async () => {
  const moved = vi.spyOn(HTMLElement.prototype, "scrollIntoView");
  const [range, setRange] = createSignal("day");
  render(() => (
    <SlidingTabs.Root value={range()}>
      <SlidingTabs.List aria-label="Range">
        <SlidingTabs.Trigger value="hour">1 hour</SlidingTabs.Trigger>
        <SlidingTabs.Trigger value="day">24 hours</SlidingTabs.Trigger>
        <SlidingTabs.Trigger value="week">7 days</SlidingTabs.Trigger>
      </SlidingTabs.List>
    </SlidingTabs.Root>
  ));
  expect(await screen.findByRole("tab", { name: "24 hours", selected: true })).toBeVisible();
  setRange("week");
  await waitFor(() => expect(moved).toHaveBeenCalled());
  expect(moved.mock.contexts).toEqual([screen.getByRole("tab", { name: "7 days", selected: true })]);
});
