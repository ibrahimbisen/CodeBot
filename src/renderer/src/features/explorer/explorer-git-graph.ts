import type { ExplorerGitCommit } from "@codebot/contracts/ipc";

const GIT_GRAPH_COLORS = 6;

type GitGraphPart = "top" | "bottom" | "full";

interface GitGraphLine {
  from: number;
  to: number;
  color: number;
  part: GitGraphPart;
}

interface GitGraphLane {
  lane: number;
  color: number;
}

export interface GitGraphRow {
  lane: number;
  color: number;
  lines: GitGraphLine[];
  below: GitGraphLane[];
  width: number;
}

type GitRefKind = "head" | "branch" | "remote" | "tag";

export interface GitRefLabel {
  kind: GitRefKind;
  name: string;
  current: boolean;
}

const KNOWN_REMOTES = ["origin", "upstream"];

function freeLane(lanes: readonly (string | null)[]): number {
  const free = lanes.indexOf(null);
  return free === -1 ? lanes.length : free;
}

export function layoutGitGraph(commits: readonly Pick<ExplorerGitCommit, "hash" | "parents">[]): GitGraphRow[] {
  const lanes: (string | null)[] = [];
  const colors: number[] = [];
  let nextColor = 0;
  const takeColor = () => {
    const color = nextColor % GIT_GRAPH_COLORS;
    nextColor += 1;
    return color;
  };
  const rows: GitGraphRow[] = [];
  for (const commit of commits) {
    let lane = lanes.indexOf(commit.hash);
    if (lane === -1) {
      lane = freeLane(lanes);
      lanes[lane] = null;
      colors[lane] = takeColor();
    }
    const color = colors[lane] ?? 0;
    const before = lanes.slice();
    const lines: GitGraphLine[] = [];
    before.forEach((expected, at) => {
      if (expected !== commit.hash) return;
      lines.push({ from: at, to: lane, color: colors[at] ?? 0, part: "top" });
      lanes[at] = null;
    });
    commit.parents.forEach((parent, index) => {
      let target = lanes.indexOf(parent);
      if (target === -1) {
        target = index === 0 && lanes[lane] === null ? lane : freeLane(lanes);
        lanes[target] = parent;
        if (!(index === 0 && target === lane)) colors[target] = takeColor();
      }
      lines.push({ from: lane, to: target, color: colors[target] ?? 0, part: "bottom" });
    });
    before.forEach((expected, at) => {
      if (expected !== null && expected !== commit.hash)
        lines.push({ from: at, to: at, color: colors[at] ?? 0, part: "full" });
    });
    while (lanes.length > 0 && lanes[lanes.length - 1] === null) {
      lanes.pop();
      colors.length = lanes.length;
    }
    const below: GitGraphLane[] = [];
    lanes.forEach((expected, at) => {
      if (expected !== null) below.push({ lane: at, color: colors[at] ?? 0 });
    });
    rows.push({ lane, color, lines, below, width: Math.max(before.length, lanes.length, lane + 1) });
  }
  return rows;
}

export function gitRemoteNames(upstream: string | null | undefined): string[] {
  const remote = upstream?.split("/")[0];
  return remote && !KNOWN_REMOTES.includes(remote) ? [...KNOWN_REMOTES, remote] : KNOWN_REMOTES;
}

export function gitRefLabels(refs: readonly string[], remotes: readonly string[]): GitRefLabel[] {
  const labels: GitRefLabel[] = [];
  for (const ref of refs) {
    if (ref === "HEAD") labels.push({ kind: "head", name: ref, current: true });
    else if (ref.startsWith("HEAD -> ")) labels.push({ kind: "branch", name: ref.slice(8), current: true });
    else if (ref.startsWith("tag: ")) labels.push({ kind: "tag", name: ref.slice(5), current: false });
    else if (ref.endsWith("/HEAD")) continue;
    else
      labels.push({
        kind: remotes.some((remote) => ref.startsWith(`${remote}/`)) ? "remote" : "branch",
        name: ref,
        current: false,
      });
  }
  return labels.sort((first, second) => Number(second.current) - Number(first.current));
}

const relativeFormats = new Map<string, Intl.RelativeTimeFormat>();

const TIME_STEPS: readonly [Intl.RelativeTimeFormatUnit, number][] = [
  ["second", 60],
  ["minute", 60],
  ["hour", 24],
  ["day", 7],
  ["week", 4.35],
  ["month", 12],
  ["year", Number.POSITIVE_INFINITY],
];

export function gitTimeAgo(locale: string, at: number, now: number): string {
  let format = relativeFormats.get(locale);
  if (!format) {
    format = new Intl.RelativeTimeFormat(locale, { numeric: "auto", style: "short" });
    relativeFormats.set(locale, format);
  }
  let value = Math.min(0, at - now) / 1_000;
  for (const [unit, size] of TIME_STEPS) {
    if (Math.abs(value) < size) return format.format(Math.round(value), unit);
    value /= size;
  }
  return format.format(Math.round(value), "year");
}
