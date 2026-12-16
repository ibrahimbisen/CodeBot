/** The places a File output may write to. The host checks again when the step runs; this is only the early message. */

const CLOUD_ROOTS = [
  ["library", "mobile documents", "com~apple~clouddocs"],
  ["library", "cloudstorage"],
] as const;

const SYSTEM_ROOTS = ["tmp", "private", "etc", "var", "usr", "bin", "sbin", "system", "applications", "library", "opt"];

/** The reason a path is refused ("outside", "dot", "app", "library", "parent", "relative"), or undefined when it may be fine. */
export type OutputPathProblem = "relative" | "parent" | "dot" | "app" | "library" | "outside";

export function outputPathProblem(raw: string): OutputPathProblem | undefined {
  const path = raw.trim().replaceAll("\\", "/");
  if (path === "") return undefined;
  const home = path === "~" || path.startsWith("~/");
  const windows = /^[a-zA-Z]:\//.test(path);
  if (!home && !path.startsWith("/") && !windows) return "relative";
  const parts = path.split("/").filter((part) => part !== "" && part !== "~" && !/^[a-zA-Z]:$/.test(part));
  if (parts.includes("..")) return "parent";
  const names = parts.map((part) => part.toLowerCase());
  if (names.some((name) => name.startsWith("."))) return "dot";
  if (names.some((name) => name.endsWith(".app"))) return "app";
  const first = names[0];
  if (!home && !windows && first !== undefined && SYSTEM_ROOTS.includes(first)) return "outside";
  const below = home ? names : names[0] === "users" || names[0] === "home" ? names.slice(2) : undefined;
  if (below === undefined) return first === "volumes" ? undefined : windows ? undefined : "outside";
  if (below[0] === "library") {
    const allowed = CLOUD_ROOTS.some((root) => root.every((name, index) => below[index] === name));
    return allowed ? undefined : "library";
  }
  return undefined;
}
