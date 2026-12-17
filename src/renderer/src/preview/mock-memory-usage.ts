import type { CodeBotDesktopApi, MemoryPart, MemoryPartKind, MemoryUsage } from "@codebot/contracts/ipc";

const MEGABYTE = 1024 ** 2;
const POINTS = 60;

interface PreviewPart {
  id: string;
  kind: MemoryPartKind;
  megabytes: number;
  processCount: number;
  program: string;
  growth?: number;
  agent?: { id: string; name: string };
}

const PARTS: readonly PreviewPart[] = [
  { id: "app", kind: "app", megabytes: 290, processCount: 1, program: "codebot" },
  {
    id: "windows",
    kind: "windows",
    megabytes: 860,
    processCount: 4,
    program: "com.apple.WebKit.WebContent",
    growth: 180,
  },
  { id: "graphics", kind: "graphics", megabytes: 92, processCount: 2, program: "com.apple.WebKit.GPU" },
  { id: "browser", kind: "browser", megabytes: 410, processCount: 7, program: "Google Chrome" },
  {
    id: "agent:chief",
    kind: "agent",
    megabytes: 720,
    processCount: 6,
    program: "claude",
    agent: { id: "chief", name: "Chief" },
  },
  { id: "other", kind: "other", megabytes: 64, processCount: 5, program: "velmd" },
];

function previewPart(part: PreviewPart): MemoryPart {
  const bytes = part.megabytes * MEGABYTE;
  const tools = Math.round(bytes / 4);
  return {
    id: part.id,
    kind: part.kind,
    agents: part.agent ? [part.agent] : [],
    bytes,
    processCount: part.processCount,
    roles: part.agent
      ? [
          { kind: "main", bytes: bytes - 2 * tools, processCount: 1 },
          { kind: "tools", bytes: tools, processCount: 3 },
          { kind: "dev-server", bytes: tools, processCount: 2 },
        ]
      : [{ kind: "main", bytes, processCount: part.processCount }],
    programs: [{ name: part.program, bytes, processCount: part.processCount }],
    hourChangeBytes: (part.growth ?? 2) * MEGABYTE,
    possibleLeak: part.growth ? { growthBytes: part.growth * MEGABYTE, minutes: 30, whileIdle: true } : null,
  };
}

function previewUsage(hours: number): MemoryUsage {
  const now = Date.now();
  const step = (hours * 3_600_000) / POINTS;
  const points = Array.from({ length: POINTS }, (_, index) => index);
  return {
    at: now,
    measure: "footprint",
    computerBytes: 24 * 1024 ** 3,
    bytes: PARTS.reduce((total, part) => total + part.megabytes * MEGABYTE, 0),
    processCount: PARTS.reduce((total, part) => total + part.processCount, 0),
    parts: PARTS.map(previewPart).sort((a, b) => b.bytes - a.bytes),
    history: {
      at: points.map((index) => Math.round(now - (POINTS - index) * step)),
      parts: PARTS.map((part) => ({
        id: part.id,
        bytes: points.map((index) => {
          const growth = part.growth ?? 0;
          return Math.round((part.megabytes - growth + (growth * index) / POINTS + (index % 5)) * MEGABYTE);
        }),
      })),
    },
  };
}

export function createMockMemoryUsage(): Pick<CodeBotDesktopApi, "memoryUsage"> {
  return {
    memoryUsage: {
      read: async ({ hours }) => previewUsage(hours),
      report: async () => ({ text: "CodeBot memory report\nPreview data" }),
    },
  };
}
