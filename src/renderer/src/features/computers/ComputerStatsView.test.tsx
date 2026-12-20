import type { MachineMetrics } from "@codebot/contracts/ipc";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { describe, expect, it } from "vitest";
import { ComputerStatsView } from "./ComputersPageView";

const GB = 1_000_000_000;

const reading: MachineMetrics = {
  diskUsedBytes: 600 * GB,
  diskFreeBytes: 400 * GB,
  diskTotalBytes: 1000 * GB,
  memoryAvailableBytes: 8 * GB,
  memoryTotalBytes: 32 * GB,
  cpuPercent: 3,
  cpuMillicores: 16_000,
  gpuPercent: 10,
  checkedAt: "2026-12-20T10:00:00.000Z",
};

function bars(): string[] {
  return screen.getAllByRole("progressbar").map((bar) => bar.getAttribute("aria-label") ?? "");
}

describe("the stats of one computer row", () => {
  it("shows every GPU and every drive with its name", () => {
    render(() => (
      <ComputerStatsView
        stats={{
          kind: "reading",
          metrics: {
            ...reading,
            gpus: [
              { name: "Intel(R) UHD Graphics 770", percent: 0 },
              { name: "NVIDIA GeForce RTX 4070 Ti", percent: 12 },
              { name: "NVIDIA GeForce RTX 5060", percent: null },
            ],
            disks: [
              { name: "", mount: "C:", freeBytes: 400 * GB, totalBytes: 1000 * GB },
              { name: "Data", mount: "D:", freeBytes: 1500 * GB, totalBytes: 2000 * GB },
            ],
          },
        }}
      />
    ));
    expect(bars()).toEqual(["CPU", "Memory", "GPU", "GPU", "GPU", "Disk", "Disk"]);
    for (const name of ["UHD Graphics 770", "RTX 4070 Ti", "RTX 5060"]) expect(screen.getByText(name)).toBeTruthy();
    expect(screen.getByText(/^C: · 400(\.0)? GB free of 1(\.0)? TB$/)).toBeTruthy();
    expect(screen.getByText(/^Data \(D:\) · 1\.5 TB free of 2(\.0)? TB$/)).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("keeps the single GPU and disk of an older host", () => {
    render(() => <ComputerStatsView stats={{ kind: "reading", metrics: reading }} />);
    expect(bars()).toEqual(["CPU", "Memory", "GPU", "Disk"]);
    expect(screen.getByText(/^400(\.0)? GB free of 1(\.0)? TB$/)).toBeTruthy();
  });

  it("folds a long list behind +N more", () => {
    const disks = Array.from({ length: 8 }, (_, index) => ({
      name: `Drive ${index + 1}`,
      mount: `/Volumes/Drive ${index + 1}`,
      freeBytes: GB,
      totalBytes: 2 * GB,
    }));
    render(() => <ComputerStatsView stats={{ kind: "reading", metrics: { ...reading, gpus: [], disks } }} />);
    expect(bars()).toHaveLength(8);
    const more = screen.getByRole("button", { name: "+2 more" });
    expect(more.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(more);
    flush();
    expect(bars()).toHaveLength(10);
    expect(screen.getByText(/^Drive 8 · /)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Show less" }));
    flush();
    expect(bars()).toHaveLength(8);
  });
});
