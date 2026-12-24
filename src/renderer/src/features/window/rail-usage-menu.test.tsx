import { LogIn } from "@codebot/ui";
import { accountUsageProviderRows } from "@codebot/ui/features/account/account-usage-view";
import { PageRail } from "@codebot/ui/features/window/PageRail";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";

const rows = accountUsageProviderRows({
  limits: [{ id: "claude", primary: null, secondary: { usedPercent: 20, windowDurationMins: 10_080, resetsAt: null } }],
});

describe("the right-click menu of a usage ring", () => {
  it("closes the usage pop-up and keeps it closed", async () => {
    vi.stubGlobal(
      "ResizeObserver",
      class {
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );
    render(() => (
      <PageRail
        hidden={false}
        current="agents"
        pinned={[]}
        onPinChange={() => undefined}
        usageRows={rows}
        usageMenu={() => [{ label: "Sign in to Claude", icon: LogIn, open: () => undefined }]}
        onAgents={() => undefined}
        onUsage={() => undefined}
        onSettings={() => undefined}
        help={<span />}
      />
    ));
    const ring = screen.getByRole("button", { name: /^Claude/ });
    const popup = () => screen.queryByRole("heading", { name: "Usage" });
    const hover = ring.closest(".ui-motion-tooltip-trigger");
    if (!hover) throw new Error("no tooltip trigger");
    fireEvent.pointerEnter(hover, { pointerType: "mouse" });
    fireEvent.focusIn(ring);
    fireEvent.pointerEnter(ring, { pointerType: "mouse" });
    await waitFor(() => expect(popup()).not.toBeNull());
    fireEvent.contextMenu(ring);
    await screen.findByRole("menuitem", { name: "Sign in to Claude" });
    await waitFor(() => expect(popup()).toBeNull());
    vi.useFakeTimers();
    fireEvent.pointerEnter(ring, { pointerType: "mouse" });
    fireEvent.click(ring);
    await vi.advanceTimersByTimeAsync(400);
    expect(popup()).toBeNull();
    vi.useRealTimers();
  });
});
