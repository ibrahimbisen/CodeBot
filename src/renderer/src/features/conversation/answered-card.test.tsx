import { type ConversationUiBlock, UI_BLOCK_VERSION } from "@codebot/contracts/ui-blocks";
import { cleanup, fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal, Show } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import { UiBlockPrompt } from "./UiBlockPrompt";

const card: ConversationUiBlock = {
  version: UI_BLOCK_VERSION,
  blockId: "card",
  spec: { type: "confirm", title: "Order the tea?", actions: [{ id: "order", label: "Order", style: "primary" }] },
  state: { status: "pending" },
};

function show(arrives: boolean) {
  const [block, setBlock] = createSignal<ConversationUiBlock | null>(card);
  const answer = vi.fn(async () => {
    setBlock(null);
    return arrives;
  });
  render(() => (
    <Show when={block()}>
      {(open) => (
        <UiBlockPrompt
          block={open()}
          agents={[]}
          onSelectAgent={() => {}}
          onOpenLink={() => {}}
          onAnswer={answer}
          onUnsentPreviewChange={() => {}}
        />
      )}
    </Show>
  ));
  return answer;
}

afterEach(cleanup);

describe("a card that goes away with its answer", () => {
  it.each([true, false])("leaves no error behind (the answer arrived: %s)", async (arrives) => {
    const reasons: unknown[] = [];
    const keep = (reason: unknown) => reasons.push(reason);
    process.on("unhandledRejection", keep);
    const answer = show(arrives);
    fireEvent.click(screen.getByRole("button", { name: "Order" }));
    await waitFor(() => expect(answer).toHaveBeenCalledTimes(1));
    await answer.mock.results[0]?.value;
    await new Promise((resolve) => setImmediate(resolve));
    process.off("unhandledRejection", keep);
    expect(reasons).toEqual([]);
    expect(screen.queryByText("Order the tea?")).toBeNull();
  });
});
