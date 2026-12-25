import { SeekSlider, SliderField } from "@codebot/ui";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { createSignal, flush } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const prototype = Element.prototype;
const before = {
  set: prototype.setPointerCapture,
  has: prototype.hasPointerCapture,
  release: prototype.releasePointerCapture,
};

beforeEach(() => {
  const captured = new WeakSet<Element>();
  prototype.setPointerCapture = function capture() {
    captured.add(this);
  };
  prototype.hasPointerCapture = function hasCapture() {
    return captured.has(this);
  };
  prototype.releasePointerCapture = function releaseCapture() {
    captured.delete(this);
  };
  vi.spyOn(prototype, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 100, 10));
});

afterEach(() => {
  prototype.setPointerCapture = before.set;
  prototype.hasPointerCapture = before.has;
  prototype.releasePointerCapture = before.release;
});

function showField(disabled = false) {
  const saved = vi.fn();
  render(() => {
    const [value, setValue] = createSignal(50);
    return (
      <SliderField
        label="At least left"
        value={value()}
        minValue={0}
        maxValue={100}
        disabled={disabled}
        formatValue={(next) => `${next} %`}
        onChange={setValue}
        onChangeEnd={saved}
      />
    );
  });
  flush();
  return saved;
}

function showPlayer() {
  const saved = vi.fn();
  render(() => {
    const [value, setValue] = createSignal(50);
    return (
      <SeekSlider
        label="Position"
        value={value()}
        maxValue={100}
        formatValue={(next) => `${next} s`}
        onChange={setValue}
        onChangeEnd={saved}
      >
        <span>sound picture</span>
      </SeekSlider>
    );
  });
  flush();
  return saved;
}

const handle = () => screen.getByRole("slider");
const at = (clientX: number) => ({ clientX, clientY: 5, pointerId: 1, button: 0, pointerType: "mouse" });

async function settle(): Promise<void> {
  await Promise.resolve();
  flush();
}

async function drag(positions: number[]): Promise<void> {
  fireEvent.pointerDown(handle(), at(50));
  await settle();
  for (const position of positions) {
    fireEvent.pointerMove(handle(), at(position));
    await settle();
  }
  fireEvent.pointerUp(handle(), at(positions.at(-1) ?? 50));
}

describe("the end of a slider change", () => {
  it("gives the last value of a drag once", async () => {
    const saved = showField();
    await drag([60, 70, 80]);
    expect(handle().getAttribute("aria-valuenow")).toBe("80");
    expect(saved.mock.calls).toEqual([[80]]);
  });

  it("gives the value of an arrow key once", async () => {
    const saved = showField();
    handle().focus();
    fireEvent.keyDown(handle(), { key: "ArrowRight" });
    await settle();
    fireEvent.keyUp(handle(), { key: "ArrowRight" });
    handle().blur();
    await settle();
    expect(saved.mock.calls).toEqual([[51]]);
  });

  it("does nothing when the slider is turned off", async () => {
    const saved = showField(true);
    await drag([60]);
    expect(saved).not.toHaveBeenCalled();
  });

  it("gives the last value when the handle of a player is dragged", async () => {
    const saved = showPlayer();
    await drag([60, 70, 80]);
    expect(saved.mock.calls).toEqual([[80]]);
  });

  it("gives the place of a click on a player once", async () => {
    const saved = showPlayer();
    const picture = screen.getByText("sound picture");
    fireEvent.pointerDown(picture, at(66));
    await settle();
    expect(saved).not.toHaveBeenCalled();
    fireEvent.pointerUp(picture, at(66));
    expect(saved.mock.calls).toEqual([[66]]);
  });
});
