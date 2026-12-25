import type { Routine } from "@codebot/contracts/ipc";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { afterEach, describe, expect, it } from "vitest";
import { createMockCodeBot } from "../../preview/mock-codebot";
import { RoutineChatCard } from "./RoutineChatCard";

const NOW = "2026-12-24T09:00:00.000Z";

const ROUTINE: Routine = {
  id: "routine-1",
  agentId: "chief",
  name: "Morning",
  instruction: "Say hello.",
  active: true,
  timezone: "UTC",
  trigger: {
    id: "trigger-1",
    routineId: "routine-1",
    schedule: { kind: "daily", time: "09:00" },
    nextRunAt: "2026-12-25T09:00:00.000Z",
    createdAt: NOW,
    updatedAt: NOW,
  },
  createdAt: NOW,
  updatedAt: NOW,
};

let end: (() => void) | undefined;

afterEach(() => end?.());

describe("the card of a routine in a chat", () => {
  it("keeps the field for a cron rule after the save", async () => {
    const before = window.codebot;
    const mock = createMockCodeBot({ routines: { chief: [ROUTINE] } });
    window.codebot = mock.api;
    end = () => {
      mock.dispose();
      window.codebot = before;
    };
    render(() => (
      <RoutineChatCard action="created" agentId="chief" routine={ROUTINE} onOpenRoutine={() => undefined} />
    ));
    fireEvent.pointerDown(screen.getByRole("button", { name: /Frequency/ }), { button: 0, pointerType: "mouse" });
    const option = await screen.findByRole("option", { name: "Custom", hidden: true });
    fireEvent.pointerDown(option, { button: 0, pointerType: "mouse" });
    fireEvent.pointerUp(option, { button: 0, pointerType: "mouse" });
    fireEvent.click(option);
    await waitFor(async () => {
      const [saved] = await mock.api.agent.listRoutines("chief");
      expect(saved?.trigger.schedule).toEqual({ kind: "custom", expression: "0 9 * * *" });
    });
    await screen.findByText(/^Saved/);
    expect(screen.getByRole("textbox", { name: "Cron expression" })).toHaveValue("0 9 * * *");
  });
});
