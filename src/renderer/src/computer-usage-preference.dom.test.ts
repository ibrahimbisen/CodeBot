import { flush } from "solid-js";
import { afterEach, describe, expect, it } from "vitest";
import { setComputerUsage, useComputerUsage } from "./computer-usage-preference";

const KEY = "codebot:computer-usage";

describe("the setting for the use of each computer", () => {
  afterEach(() => {
    setComputerUsage(true);
    flush();
  });

  it("is on at first and keeps only the choice to turn it off", () => {
    const shown = useComputerUsage();
    expect(shown()).toBe(true);
    setComputerUsage(false);
    flush();
    expect([shown(), window.localStorage.getItem(KEY)]).toEqual([false, "off"]);
    setComputerUsage(true);
    flush();
    expect([shown(), window.localStorage.getItem(KEY)]).toEqual([true, null]);
  });
});
