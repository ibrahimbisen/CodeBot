import { VOICE_MORPH_GOO_EXIT_MS, VoiceRecordingMorph } from "@codebot/ui/features/conversation/VoiceRecordingMorph";
import { render } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";

// The goo filter (blur plus colour matrix) is drawn in software by the web view. At rest it must be off, or every
// key press in the composer repaints a filtered layer (GPU process at 150 % CPU while typing).
afterEach(() => vi.useRealTimers());

const gooFilters = (root: ParentNode) =>
  [...root.querySelectorAll<HTMLElement>(".voice-morph-goo")].map((element) => element.style.filter);

describe("voice morph goo filter", () => {
  it("has no url() filter at rest, uses it while recording, and drops it after the exit", async () => {
    vi.useFakeTimers();
    const [recording, setRecording] = createSignal(false);
    const { container } = render(() => (
      <VoiceRecordingMorph
        recording={recording()}
        levels={[]}
        elapsedSeconds={0}
        onCancel={vi.fn()}
        onFinish={vi.fn()}
        onSend={vi.fn()}
        send={<button type="button">send</button>}
      >
        <button type="button">mic</button>
      </VoiceRecordingMorph>
    ));
    expect(gooFilters(container)).toEqual(["", ""]);
    await vi.advanceTimersByTimeAsync(VOICE_MORPH_GOO_EXIT_MS * 2);
    expect(gooFilters(container)).toEqual(["", ""]);

    setRecording(true);
    await vi.advanceTimersByTimeAsync(10);
    expect(gooFilters(container).every((filter) => filter.startsWith("url("))).toBe(true);

    setRecording(false);
    await vi.advanceTimersByTimeAsync(VOICE_MORPH_GOO_EXIT_MS - 50);
    expect(gooFilters(container).every((filter) => filter.startsWith("url("))).toBe(true);
    await vi.advanceTimersByTimeAsync(100);
    expect(gooFilters(container)).toEqual(["", ""]);
  });
});
