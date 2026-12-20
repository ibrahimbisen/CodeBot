import { INPUT_LIMITS } from "./input-limits";

const SUFFIX = "Dev";
const ENDS_WITH_DEV = /(^|\s)(dev|developer)$/i;

/**
 * The name of the first agent of a new project: the project name plus "Dev" ("Open Bot Code" gives
 * "Open Bot Code Dev"). A name that already ends in "Dev" or "Developer" stays as it is. A long name is cut
 * so that the result fits `limit`, and " Dev" stays. An empty name gives `fallback`. The Rust copy is
 * `first_agent_name` in `crates/workflows/src/project_service.rs`.
 */
export function firstAgentName(projectName: string, fallback = "", limit: number = INPUT_LIMITS.agentName): string {
  const name = projectName.trim();
  if (!name) return fallback;
  if (ENDS_WITH_DEV.test(name)) return cut(name, limit);
  const room = limit - SUFFIX.length - 1;
  return `${cut(name, room)} ${SUFFIX}`;
}

function cut(text: string, limit: number): string {
  if (text.length <= limit) return text;
  let end = limit;
  const last = text.charCodeAt(end - 1);
  if (last >= 0xd800 && last <= 0xdbff) end -= 1;
  return text.slice(0, end).trimEnd();
}
