import { render, screen, within } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";
import { computerUsageFixture, memberUsageFixture } from "../../../stories/computer-usage-fixtures";
import { ComputerUsageView } from "./ComputerUsageView";

function list(name: string): string[] {
  return within(screen.getByRole("list", { name }))
    .getAllByRole("listitem")
    .map((row) => row.textContent ?? "");
}

function segments(): number {
  return document.querySelectorAll(".computer-usage-segment").length;
}

describe("the use of one computer", () => {
  it("lists each agent, CodeBot, the rest with its programs and the free part", () => {
    render(() => (
      <ComputerUsageView name="Studio" state={{ kind: "reading", usage: computerUsageFixture(1) }} metric="cpu" />
    ));
    const rows = list("What uses the CPU of Studio");
    expect(rows).toHaveLength(4);
    expect(rows[0]).toMatch(/Ada.*55%$/);
    expect(rows[1]).toMatch(/Rest of the computer.*Xcode.*Google Chrome.*20%$/);
    expect(rows[2]).toMatch(/CodeBot.*5%$/);
    expect(rows[3]).toMatch(/Not used.*20%$/);
    expect(segments()).toBe(4);
  });

  it("puts the smallest of thirty agents together and adds sizes for the memory", () => {
    render(() => (
      <ComputerUsageView name="Studio" state={{ kind: "reading", usage: computerUsageFixture(30) }} metric="memory" />
    ));
    const rows = list("What uses the memory of Studio");
    expect(rows.length).toBeLessThanOrEqual(12);
    expect(rows.filter((row) => row.includes("Other agents"))).toHaveLength(1);
    expect(rows.every((row) => /B · (<1|\d+)%$/.test(row))).toBe(true);
    expect(segments()).toBe(rows.length);
  });

  it("shows a member no program names", () => {
    render(() => (
      <ComputerUsageView name="Studio" state={{ kind: "reading", usage: memberUsageFixture() }} metric="cpu" />
    ));
    const rows = list("What uses the CPU of Studio");
    expect(rows.some((row) => row.includes("Other agents"))).toBe(true);
    expect(rows.join(" ")).not.toContain("Xcode");
  });

  it("says when it measures and when a number is missing", () => {
    render(() => <ComputerUsageView name="Studio" state={{ kind: "loading" }} metric="cpu" />);
    expect(screen.getByRole("status").textContent).toContain("Measuring");
    render(() => (
      <ComputerUsageView
        name="Studio"
        state={{ kind: "reading", usage: { cpu: null, memory: null, memoryTotalBytes: null } }}
        metric="cpu"
      />
    ));
    expect(screen.getByText("This computer does not give this number.")).toBeTruthy();
  });
});
