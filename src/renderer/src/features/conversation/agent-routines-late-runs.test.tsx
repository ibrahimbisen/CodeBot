import type { Routine, RoutineRun } from "@codebot/contracts/ipc";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";
import { AgentRoutinesSettings } from "./AgentRoutinesSettings";
import type { RoutinesPort } from "./routines-port";

const NOW = "2026-12-24T09:00:00.000Z";

function routine(id: string, name: string): Routine {
  return {
    id,
    agentId: "chief",
    name,
    instruction: "Say hello.",
    active: true,
    timezone: "UTC",
    trigger: {
      id: `trigger-${id}`,
      routineId: id,
      schedule: { kind: "daily", time: "09:00" },
      nextRunAt: "2026-12-25T09:00:00.000Z",
      createdAt: NOW,
      updatedAt: NOW,
    },
    createdAt: NOW,
    updatedAt: NOW,
  };
}

function run(routineId: string): RoutineRun {
  return {
    id: `run-${routineId}`,
    agentId: "chief",
    routineId,
    triggerId: `trigger-${routineId}`,
    kind: "manual",
    scheduledFor: NOW,
    routineName: "Morning",
    instruction: "Say hello.",
    status: "succeeded",
    error: null,
    deliveryId: null,
    createdAt: NOW,
    updatedAt: NOW,
  };
}

function port(calls: Partial<RoutinesPort>): RoutinesPort {
  const missing = async () => {
    throw new Error("Not part of this test.");
  };
  return {
    ownerId: "chief",
    ownerNoun: "agent",
    limitPolicy: false,
    missedPolicy: false,
    onceSchedule: false,
    runIn: false,
    list: async () => [],
    listRuns: async () => [],
    save: missing,
    remove: missing,
    test: missing,
    subscribe: () => () => undefined,
    ...calls,
  };
}

describe("the runs of a routine that come late", () => {
  it("show no error after the routine is deleted", async () => {
    let routines = [routine("one", "Morning")];
    let changed = (): void => undefined;
    let refuse = (_error: Error): void => undefined;
    render(() => (
      <AgentRoutinesSettings
        port={port({
          list: async () => routines,
          listRuns: () => (routines.length > 0 ? Promise.resolve([]) : new Promise((_, reject) => (refuse = reject))),
          remove: async () => {
            routines = [];
            changed();
          },
          subscribe: (reload) => {
            changed = reload;
            return () => undefined;
          },
        })}
        onCountChange={() => undefined}
      />
    ));
    fireEvent.click(await screen.findByRole("button", { name: /Morning/ }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete" }));
    fireEvent.click(await screen.findByRole("button", { name: "Delete now" }));
    expect(await screen.findByText("No routines yet.")).toBeInTheDocument();
    refuse(new Error("This routine no longer exists."));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("stay out of the history of another routine", async () => {
    let answer = (_runs: RoutineRun[]): void => undefined;
    render(() => (
      <AgentRoutinesSettings
        port={port({
          list: async () => [routine("one", "Morning"), routine("two", "Evening")],
          listRuns: (id) => (id === "one" ? new Promise((resolve) => (answer = resolve)) : Promise.resolve([])),
        })}
        onCountChange={() => undefined}
      />
    ));
    fireEvent.click(await screen.findByRole("button", { name: /Morning/ }));
    expect(await screen.findByText("Loading…")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Back to Routines" }));
    fireEvent.click(await screen.findByRole("button", { name: /Evening/ }));
    await waitFor(() => expect(screen.getByText("No runs yet.")).toBeInTheDocument());
    answer([run("one")]);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(screen.getByText("No runs yet.")).toBeInTheDocument();
  });
});
