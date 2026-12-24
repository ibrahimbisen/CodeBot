import { ChatRowBoundary } from "@codebot/ui/features/conversation/ChatRowBoundary";
import { createChatVirtualizer } from "@codebot/ui/features/conversation/createChatVirtualizer";
import { render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal, For, flush, Loading, lazy, Show } from "solid-js";
import { beforeEach, expect, test, vi } from "vitest";
import { TestResizeObserver } from "../../../setupTests";

const ROWS = 45;
const CARD_ROW = 42;
const ESTIMATE = 128;
const CARD_HEIGHT = 300;

const cardRow = () => screen.queryByRole("article", { name: "Card" });

beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    return new DOMRect(0, 0, 600, this.getAttribute("aria-label") === "Card" ? CARD_HEIGHT : ESTIMATE);
  });
});

test("the rows of a chat get their real height when a card of the chat loads later", async () => {
  const loaded = Promise.withResolvers<{ default: () => string }>();
  const Card = lazy(() => loaded.promise);
  const [count, setCount] = createSignal(0);

  function Chat() {
    let scroll: HTMLDivElement | undefined;
    const rows = createChatVirtualizer<HTMLElement, HTMLElement>({
      count,
      getScrollElement: () => scroll ?? null,
      estimateSize: () => ESTIMATE,
      getItemKey: (index) => index,
      keyVersion: () => "",
      scrollMargin: () => 0,
    });
    return (
      <div ref={scroll}>
        <output>{rows.getTotalSize()}</output>
        <For each={rows.getVirtualItems()}>
          {(row) => (
            <article
              data-index={row.index}
              aria-label={row.index === CARD_ROW ? "Card" : `Message ${row.index}`}
              ref={rows.measureElement}
            >
              <ChatRowBoundary>
                <Show when={row.index === CARD_ROW}>
                  <Card />
                </Show>
              </ChatRowBoundary>
            </article>
          )}
        </For>
      </div>
    );
  }

  render(() => (
    <Loading fallback="Loading">
      <Chat />
    </Loading>
  ));
  await screen.findByRole("status");
  flush(() => setCount(ROWS));
  await new Promise((resolve) => requestAnimationFrame(resolve));
  expect(cardRow()).toBeNull();

  loaded.resolve({ default: () => "Card" });
  await waitFor(() => {
    const card = cardRow();
    if (card) TestResizeObserver.resize(card, "border-box");
    expect(screen.getByRole("status")).toHaveTextContent(String(ROWS * ESTIMATE + CARD_HEIGHT - ESTIMATE));
  });
});
