import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

// The dock window is transparent. WebKit repaints only the box of a moving shape, but the goo filter paints a soft edge
// outside that box. Without a larger invisible box, each animation frame left a thin line on the screen (checked with
// window captures of a transparent WKWebView window). These rules must reach past the filter: 3 times its blur.
const ui = join(__dirname, "..", "..", "..", "..", "..", "packages", "ui", "src");
const css = readFileSync(join(ui, "features", "agent-dock", "agent-dock.css"), "utf8");
const liquid = readFileSync(join(ui, "liquid.tsx"), "utf8");

function blur(): number {
  const match = /feGaussianBlur[^>]*stdDeviation="([\d.]+)"/.exec(liquid);
  if (!match?.[1]) throw new Error("no goo blur");
  return Number(match[1]);
}

function rule(selector: string): string {
  const start = css.indexOf(`${selector} {`);
  if (start < 0) return "";
  return css.slice(start, css.indexOf("}", start));
}

describe("agent dock repaint margin", () => {
  it("gives each filtered box an invisible outline wider than the filter reach", () => {
    const match = /outline:\s*([\d.]+)px solid var\(--codebot-transparent\)/.exec(rule(".agent-dock-liquid > div"));
    expect(Number(match?.[1] ?? 0)).toBeGreaterThanOrEqual(3 * blur());
  });

  it("gives each filtered path an invisible stroke wider than the filter reach", () => {
    const body = rule(".agent-dock-liquid > .agent-dock-shapes path");
    expect(body).toContain("stroke: var(--codebot-transparent)");
    const match = /stroke-width:\s*([\d.]+)px/.exec(body);
    expect(Number(match?.[1] ?? 0) / 2).toBeGreaterThanOrEqual(3 * blur());
  });
});
