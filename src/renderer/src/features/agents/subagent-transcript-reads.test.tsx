import type { ConversationSubagent, SubagentTranscript } from "@codebot/contracts/ipc";
import { BackgroundActivityPanel } from "@codebot/ui/features/agents/BackgroundActivity";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const RUNNING: ConversationSubagent = {
  id: "card-1",
  title: "Look at the logs",
  agentType: null,
  prompt: null,
  status: "running",
  startedAt: "2026-12-30T10:00:00.000Z",
  endedAt: null,
  steps: [],
  error: null,
  taskId: "task-1",
};

function transcriptWith(text: string): SubagentTranscript {
  return { task: null, steps: [{ id: text, kind: "text", text }], answer: null, omitted: 0, partial: false };
}

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

async function pass(ms: number) {
  await vi.advanceTimersByTimeAsync(ms);
  flush();
}

function openTranscript(answerAfterMs: () => number) {
  const [subagent, setSubagent] = createSignal(RUNNING);
  const reads = { started: 0, open: 0, mostOpen: 0 };
  render(() => (
    <BackgroundActivityPanel
      subagents={[subagent()]}
      processes={[]}
      readTranscript={() => {
        reads.started += 1;
        reads.open += 1;
        reads.mostOpen = Math.max(reads.mostOpen, reads.open);
        const answer = transcriptWith(`Step of read ${reads.started}`);
        return new Promise((resolve) =>
          setTimeout(() => {
            reads.open -= 1;
            resolve(answer);
          }, answerAfterMs()),
        );
      }}
    />
  ));
  flush();
  fireEvent.click(screen.getByRole("button", { name: /Look at the logs/ }));
  flush();
  fireEvent.click(screen.getByRole("button", { name: "Open transcript" }));
  flush();
  return { reads, setSubagent };
}

it("shows the steps when each answer takes longer than the time between two reads", async () => {
  const { reads } = openTranscript(() => 3_000);
  await pass(3_100);
  expect(screen.getByText("Step of read 1")).toBeTruthy();
  await pass(12_000);
  expect(reads.mostOpen).toBe(1);
  expect(reads.started).toBeLessThanOrEqual(5);
});

it("reads the last steps at once when the subagent ends during a read", async () => {
  const { reads, setSubagent } = openTranscript(() => 3_000);
  await pass(1_000);
  setSubagent({ ...RUNNING, status: "completed", endedAt: "2026-12-30T10:00:01.000Z" });
  flush();
  expect(reads.started).toBe(2);
  await pass(3_100);
  expect(screen.getByText("Step of read 2")).toBeTruthy();
});

it("starts a new read when one never answers", async () => {
  let waits = 10 * 60_000;
  const { reads } = openTranscript(() => waits);
  waits = 100;
  await pass(33_000);
  expect(reads.started).toBeGreaterThan(1);
  expect(screen.getByText(`Step of read ${reads.started}`)).toBeTruthy();
});
