import type {
  CodeBotDesktopApi,
  LivePage,
  LivePagePreview,
  LivePagePreviewProblem,
  LivePageState,
} from "@codebot/contracts/ipc";

const HOUR = 3_600_000;
const LOAD_MS = 400;
const ME = { id: "alex", name: "Alex" };
const OTHERS = [
  { id: "maya", name: "Maya Lindqvist" },
  { id: "jonas", name: "Jonas Weber" },
] as const;
const NAMES = [
  "Sprint board",
  "Travel plan",
  "Release checklist",
  "Team notes",
  "Budget overview",
  "Reading list",
  "Support metrics",
  "Workshop agenda",
] as const;

export interface MockLivePagesOptions {
  count?: number;
  complete?: boolean;
  longNames?: boolean;
  listing?: "loading" | "failed";
  previews?: "samples" | "loading" | "none" | LivePagePreviewProblem;
}

const LONG_NAME = "Quarterly planning workshop with the partner teams and every open question from the last review";

function mockPages({ count = 24, longNames = false }: MockLivePagesOptions): LivePage[] {
  const now = Date.now();
  return Array.from({ length: count }, (_, index) => {
    const mine = index % 3 !== 2;
    const owner = mine ? ME : OTHERS[index % 2 === 0 ? 0 : 1];
    const name = NAMES[index % NAMES.length] ?? NAMES[0];
    const round = Math.floor(index / NAMES.length);
    const short = round === 0 ? name : `${name} ${round + 1}`;
    const title = longNames ? `${short} ${LONG_NAME}` : short;
    return {
      path: `/Live pages/${title}.html`,
      fileId: String(1000 + index),
      name: title,
      ownerId: owner.id,
      ownerName: owner.name,
      mine,
      canEdit: mine || index % 4 !== 1,
      modifiedAt: now - index * 7 * HOUR,
      version: `sample-${index}`,
    };
  });
}

const svgUrl = (body: string) =>
  `data:image/svg+xml,${encodeURIComponent(
    `<svg xmlns="http://www.w3.org/2000/svg" width="720" height="450" font-family="sans-serif">${body}</svg>`,
  )}`;

const box = (x: number, y: number, width: number, height: number, fill: string, radius = 8) =>
  `<rect x="${x}" y="${y}" width="${width}" height="${height}" rx="${radius}" fill="${fill}"/>`;

const label = (x: number, y: number, size: number, fill: string, text: string) =>
  `<text x="${x}" y="${y}" font-size="${size}" font-weight="600" fill="${fill}">${text}</text>`;

function boardSample(): string {
  const cards = ["To do", "In progress", "Done"].map((title, column) => {
    const x = 32 + column * 224;
    const items = Array.from({ length: 4 - column }, (_, row) =>
      [
        box(x + 12, 140 + row * 68, 184, 56, "white"),
        box(x + 24, 154 + row * 68, 120 - row * 14, 8, "slategray", 4),
        box(x + 24, 172 + row * 68, 60, 8, ["tomato", "orange", "mediumseagreen"][column] ?? "gray", 4),
      ].join(""),
    );
    return box(x, 96, 208, 330, "aliceblue", 12) + label(x + 14, 126, 16, "darkslategray", title) + items.join("");
  });
  return box(0, 0, 720, 450, "lavender", 0) + label(32, 62, 28, "midnightblue", "Sprint board") + cards.join("");
}

function chartSample(): string {
  const bars = [120, 180, 150, 230, 200, 260, 290].map((height, index) =>
    box(56 + index * 90, 410 - height, 56, height, index === 6 ? "royalblue" : "lightsteelblue"),
  );
  return box(0, 0, 720, 450, "white", 0) + label(48, 72, 30, "darkslategray", "Requests by day") + bars.join("");
}

function tableSample(): string {
  const rows = Array.from({ length: 6 }, (_, row) =>
    [
      box(40, 128 + row * 50, 640, 1, "gainsboro", 0),
      box(48, 146 + row * 50, 180 - row * 12, 12, "dimgray", 6),
      box(330, 146 + row * 50, 90, 12, "darkgray", 6),
      box(560, 142 + row * 50, 90, 20, row % 2 === 0 ? "honeydew" : "mistyrose", 10),
    ].join(""),
  );
  return box(0, 0, 720, 450, "white", 0) + label(44, 80, 30, "darkslategray", "Release checklist") + rows.join("");
}

function darkSample(): string {
  const tiles = ["teal", "indigo", "firebrick", "darkgoldenrod"].map(
    (color, index) =>
      box(40 + (index % 2) * 328, 100 + Math.floor(index / 2) * 168, 312, 152, color, 16) +
      box(64 + (index % 2) * 328, 124 + Math.floor(index / 2) * 168, 120, 14, "white", 7),
  );
  return box(0, 0, 720, 450, "black", 0) + label(40, 68, 30, "white", "Support metrics") + tiles.join("");
}

const SAMPLES = [boardSample, chartSample, tableSample, darkSample];

function mockLivePagePreview(fileId: number): LivePagePreview {
  if (fileId % 5 === 3) {
    return {
      kind: "text",
      lines: [
        { kind: "heading", text: "Team notes" },
        { kind: "text", text: "We meet each Tuesday. Add your topics before noon so that everyone can read them." },
        { kind: "heading", text: "This week" },
        { kind: "item", text: "Finish the launch plan" },
        { kind: "item", text: "Check the translations" },
        { kind: "item", text: "Send the survey to the first customers" },
        { kind: "text", text: "The next workshop is on 12 December in the large room." },
      ],
    };
  }
  return { kind: "image", url: svgUrl((SAMPLES[fileId % SAMPLES.length] ?? boardSample)()) };
}

export function createMockLivePages(options: MockLivePagesOptions = {}): CodeBotDesktopApi["livePages"] {
  const pages = mockPages(options);
  const listeners = new Set<(state: LivePageState) => void>();
  let opened: LivePageState | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;

  const settle = () => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      if (!opened) return;
      opened = { ...opened, kind: "app", phase: opened.canEdit ? "live" : "read-only" };
      for (const listener of listeners) listener({ ...opened });
    }, LOAD_MS);
  };
  let folders: { text: string | null; etag: string | null } = { text: null, etag: null };
  let folderRevision = 0;
  return {
    list: async () => {
      if (options.listing === "loading") await new Promise<never>(() => undefined);
      if (options.listing === "failed") throw new Error("Cloud Sync cannot be reached.");
      return { pages: pages.map((page) => ({ ...page })), complete: options.complete ?? true };
    },
    preview: async ({ fileId }) => {
      const kind = options.previews ?? "samples";
      if (kind === "loading") await new Promise<never>(() => undefined);
      if (kind === "none") return { kind: "none" };
      if (kind !== "samples" && kind !== "loading") return { kind: "unavailable", reason: kind };
      return mockLivePagePreview(Number(fileId));
    },
    open: async ({ path, surface }) => {
      const page = pages.find((candidate) => candidate.path === path);
      opened = {
        path,
        name: page?.name ?? path,
        kind: null,
        phase: page ? "loading" : "missing",
        canEdit: page?.canEdit ?? false,
        ...(surface ? { surface } : {}),
      };
      if (page) settle();
      return { ...opened };
    },
    close: async () => {
      clearTimeout(timer);
      opened = null;
    },
    reload: async () => {
      if (!opened) return;
      opened = { ...opened, kind: null, phase: "loading" };
      for (const listener of listeners) listener({ ...opened });
      settle();
    },
    place: async () => undefined,
    openWindow: async () => undefined,
    folders: async () => ({ ...folders }),
    saveFolders: async ({ text, etag }) => {
      if (etag !== folders.etag) throw new Error("HTTP 412");
      folders = { text, etag: `mock-${++folderRevision}` };
      return { ...folders };
    },
    onChanged: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}
