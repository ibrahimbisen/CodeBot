/** The files that an update of a community skill adds, changes or removes (the Rust installer sends them). */
export interface SkillUpdateChanges {
  skillId?: string;
  name?: string;
  added: string[];
  changed: string[];
  removed: string[];
  scripts: string[];
}

const PREFIX = "UPDATE_CHANGED:";

function names(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];
}

/** The changes in an "UPDATE_CHANGED:" install error, or null for any other error. */
export function skillUpdateChanges(cause: unknown): SkillUpdateChanges | null {
  const message = cause instanceof Error ? cause.message : String(cause);
  const start = message.indexOf(PREFIX);
  if (start < 0) return null;
  const rest = message.slice(start + PREFIX.length);
  const end = rest.lastIndexOf("}");
  if (end < 0) return null;
  try {
    const parsed = JSON.parse(rest.slice(0, end + 1));
    if (typeof parsed !== "object" || parsed === null) return null;
    const read = (key: string) => names(Object.entries(parsed).find(([name]) => name === key)?.[1]);
    const text = (key: string) => {
      const value = Object.entries(parsed).find(([name]) => name === key)?.[1];
      return typeof value === "string" ? value : undefined;
    };
    const skillId = text("skillId");
    const name = text("name");
    return {
      ...(skillId ? { skillId } : {}),
      ...(name ? { name } : {}),
      added: read("added"),
      changed: read("changed"),
      removed: read("removed"),
      scripts: read("scripts"),
    };
  } catch {
    return null;
  }
}
