import { MotionTooltip } from "@codebot/ui";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";

describe("the card of a ring", () => {
  it("takes the focus on its first button when a key opens it", async () => {
    render(() => (
      <MotionTooltip openOnPress content={<button type="button">Use this account</button>}>
        <button type="button">Ring</button>
      </MotionTooltip>
    ));
    fireEvent.click(screen.getByRole("button", { name: "Ring" }), { detail: 0 });
    await waitFor(() => expect(screen.getByRole("button", { name: "Use this account" })).toHaveFocus());
  });
});
