import { describe, expect, it } from "vitest";
import { decodeComputerUsage, decodeOptionalComputerUsage } from "./ipc-machine-usage";
import { MACHINE_USAGE_CODECS, MACHINE_USAGE_ROUTES } from "./team-protocol/machine-usage-v1";

const agent = { id: "a", name: "Ada", avatarSeed: "seed:1", avatarHue: 30 };

function answer(shares: [number, number] = [2_500, 7_500]) {
  return {
    cpu: {
      parts: [
        { kind: "free", share: shares[1], agents: [] },
        { kind: "agent", share: shares[0], agents: [agent] },
      ],
      programs: [{ name: "Xcode", share: 120 }],
    },
    memory: null,
    memoryTotalBytes: 16,
  };
}

describe("the use of a computer by agent", () => {
  it("reads the parts with the look of each agent", () => {
    expect(decodeComputerUsage(answer())).toEqual({
      cpu: {
        parts: [
          { kind: "free", share: 7_500, agents: [] },
          {
            kind: "agent",
            share: 2_500,
            agents: [{ id: "a", name: "Ada", look: { avatarSeed: "seed:1", avatarHue: 30 } }],
          },
        ],
        programs: [{ name: "Xcode", share: 120 }],
      },
      memory: null,
      memoryTotalBytes: 16,
    });
    expect(decodeOptionalComputerUsage(null)).toBeNull();
  });

  it("refuses parts that do not make the whole computer", () => {
    expect(() => decodeComputerUsage(answer([2_500, 7_000]))).toThrow("Invalid computer use.");
    expect(() => decodeComputerUsage({ cpu: null, memory: null })).toThrow("Invalid computer use.");
  });

  it("gives a member no program names and drops fields that the route does not have", () => {
    const codec = MACHINE_USAGE_CODECS.get(MACHINE_USAGE_ROUTES.usage);
    const member = answer();
    const { programs: _, ...division } = member.cpu;
    const sent = { ...member, cpu: { ...division, commands: ["secret"] } };
    expect(codec?.response(200, sent)).toEqual({ ...member, cpu: division });
    expect(decodeComputerUsage({ ...member, cpu: division }).cpu?.programs).toEqual([]);
    expect(() =>
      codec?.response(200, { ...member, cpu: { parts: [{ kind: "robot", share: 1, agents: [] }] } }),
    ).toThrow();
  });
});
