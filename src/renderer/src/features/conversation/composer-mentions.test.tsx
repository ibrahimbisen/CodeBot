// The @ list of a group chat: people first, then agents, and a typed part of a name finds them.
import type { ComposerAgent } from "@codebot/ui/data";
import { ComposerEditor } from "@codebot/ui/features/conversation/ComposerEditor";
import { cleanup, render, screen } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";

const agent = (id: string, name: string): ComposerAgent => ({
  id,
  name,
  title: "",
  description: "",
  avatarSeed: id,
  avatarHue: null,
  avatarUrl: null,
});

vi.stubGlobal("matchMedia", (query: string) => ({
  matches: true,
  media: query,
  addEventListener: () => undefined,
  removeEventListener: () => undefined,
}));

function mount() {
  const [value, setValue] = createSignal("");
  render(() => (
    <ComposerEditor
      agentId="channel"
      agents={[agent("a1", "Müller bot"), agent("a2", "Research")]}
      people={[
        { memberId: "p1", name: "Jo Mueller" },
        { memberId: "p2", name: "Zoë Müller" },
        { memberId: "p3", name: "Muriel" },
      ]}
      everyoneMention
      value={value()}
      placeholder="Message"
      ariaLabel="Message"
      disabled={false}
      onValueChange={setValue}
      onSubmit={() => undefined}
    />
  ));
  const editor = screen.getByRole("textbox", { name: "Message" });
  editor.focus();
  const type = (text: string) => {
    for (const data of text) {
      editor.dispatchEvent(
        new InputEvent("beforeinput", { inputType: "insertText", data, bubbles: true, cancelable: true }),
      );
      flush();
    }
  };
  const options = () => screen.queryAllByRole("option").map((option) => option.textContent ?? "");
  return { value, type, options };
}

describe("the @ list of a group chat", () => {
  afterEach(cleanup);
  it("lists people before agents", () => {
    const { type, options } = mount();
    type("@");
    const listed = options();
    expect(listed[0]).toContain("Jo Mueller");
    expect(listed[3]).toContain("Müller bot");
  });

  it("puts the name that starts with the typed part first and reads ü like u", () => {
    const { type, options } = mount();
    type("@mu");
    const listed = options();
    expect(listed).toHaveLength(4);
    expect(listed[0]).toContain("Muriel");
    expect(listed.some((text) => text.includes("Zoë Müller"))).toBe(true);
  });
});
