import { MediaFilePreview } from "@codebot/ui/features/conversation/MediaFilePreview";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";

function show(options: { autoplay?: boolean; readyState?: number; playing?: boolean } = {}) {
  render(() => (
    <MediaFilePreview kind="video" src="blob:clip" name="Clip" autoplay={options.autoplay} preload="metadata" />
  ));
  const video = screen.getByLabelText("Clip");
  if (!(video instanceof HTMLVideoElement)) throw new Error("no video");
  const sought: number[] = [];
  Object.defineProperties(video, {
    readyState: { value: options.readyState ?? HTMLMediaElement.HAVE_METADATA },
    paused: { value: options.playing !== true },
    currentTime: { get: () => sought.at(-1) ?? 0, set: (seconds: number) => sought.push(seconds) },
  });
  fireEvent(video, new Event("loadedmetadata"));
  return sought;
}

describe("the first picture of a video", () => {
  it("is asked for when only the length and the size are loaded", () => {
    expect(show()).toEqual([0.001]);
  });

  it("is not asked for when it shows already", () => {
    expect(show({ readyState: HTMLMediaElement.HAVE_CURRENT_DATA })).toEqual([]);
  });

  it("does not move a video that plays", () => {
    expect(show({ playing: true })).toEqual([]);
  });

  it("does not move a video that starts by itself", () => {
    expect(show({ autoplay: true })).toEqual([]);
  });
});
