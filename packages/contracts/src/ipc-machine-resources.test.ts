import { describe, expect, it } from "vitest";
import { decodeMachineMetrics } from "./ipc-machine-resources";
import { MACHINE_LOAD_CODECS, MACHINE_LOAD_ROUTES } from "./team-protocol/machine-load-v1";

const base = {
  diskUsedBytes: 1,
  diskFreeBytes: 1,
  diskTotalBytes: 2,
  memoryAvailableBytes: 1,
  memoryTotalBytes: 2,
  cpuPercent: 3,
  cpuMillicores: 1000,
  checkedAt: "2026-12-20T10:00:00.000Z",
};

describe("the GPU and drive lists of a machine reading", () => {
  it("keeps valid lists and leaves out a list that is not valid", () => {
    const gpus = [{ name: "Card", percent: 4 }, { name: "Other card" }];
    const disks = [{ name: "", mount: "C:", freeBytes: 1, totalBytes: 2 }];
    expect(decodeMachineMetrics({ ...base, gpus, disks })).toEqual({
      ...base,
      gpus: [
        { name: "Card", percent: 4 },
        { name: "Other card", percent: null },
      ],
      disks,
    });
    const bad = decodeMachineMetrics({
      ...base,
      gpus: [{ name: "Card", percent: 101 }],
      disks: [{ name: "", mount: "C:", freeBytes: 3, totalBytes: 2 }],
    });
    expect(bad).toEqual(base);
    expect(decodeMachineMetrics(base)).toEqual(base);
  });

  it("lets the load route carry the lists for owners and admins", () => {
    const codec = MACHINE_LOAD_CODECS.get(MACHINE_LOAD_ROUTES.load);
    const load = {
      cpuPercent: 1,
      cpuMillicores: 1000,
      memoryAvailableBytes: 1,
      memoryTotalBytes: 2,
      gpuPercent: null,
      gpus: [{ name: "Card", percent: null }],
      disks: [{ name: "Data", mount: "D:", freeBytes: 1, totalBytes: 2 }],
    };
    expect(codec?.response(200, load)).toEqual(load);
  });
});
