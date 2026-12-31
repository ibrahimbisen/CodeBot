import { afterEach, describe, expect, it, vi } from "vitest";
import { installReclaim, pageHoldsNothing } from "./reclaim";

function type(element: HTMLInputElement | HTMLTextAreaElement, value: string): void {
  element.value = value;
  element.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("reclaim answer of an overlay page", () => {
  const invoke = vi.fn((_cmd: string, _args?: unknown) => Promise.resolve(null));
  installReclaim(invoke);

  afterEach(() => {
    document.body.replaceChildren();
    invoke.mockClear();
  });

  it("is clean when nothing was typed, and says so to the shell", () => {
    window.__codebotOverlayReclaim?.();
    expect(invoke).toHaveBeenCalledWith("ipc_invoke", { channel: "shell:overlays-reclaim", args: [{ clean: true }] });
  });

  it("keeps text that was typed and not sent, also after its field left the page", () => {
    const field = document.createElement("textarea");
    document.body.append(field);
    type(field, "half a message");
    expect(pageHoldsNothing()).toBe(false);
    field.remove();
    expect(pageHoldsNothing()).toBe(false);
    window.__codebotOverlayReclaim?.();
    expect(invoke).toHaveBeenCalledWith("ipc_invoke", { channel: "shell:overlays-reclaim", args: [{ clean: false }] });
    field.value = "";
    expect(pageHoldsNothing()).toBe(true);
  });

  it("keeps a voice recording that waits for another try", () => {
    document.documentElement.setAttribute("data-voice-in-use", "");
    expect(pageHoldsNothing()).toBe(false);
    document.documentElement.removeAttribute("data-voice-in-use");
    expect(pageHoldsNothing()).toBe(true);
  });

  it("does not count check boxes", () => {
    const box = document.createElement("input");
    box.type = "checkbox";
    document.body.append(box);
    box.dispatchEvent(new Event("input", { bubbles: true }));
    expect(pageHoldsNothing()).toBe(true);
  });
});
