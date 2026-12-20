// Sends every read route of the table as one person and sorts the answers.
import { getRoutes } from "./routes";
import type { World } from "./world";

export type RoleName = "owner" | "admin" | "member" | "guest";

export interface SweepResult {
  total: number;
  ok: number;
  refused: number;
  needInput: number;
  unreadable: string[];
  errors5xx: string[];
  lostConnection: string[];
  leaks: string[];
  stillOnline: boolean;
  answers: Record<string, number>;
  /** How often each host message came back (the client reports a 4xx answer as a failed request with the host's text). */
  messages: Record<string, number>;
}

const GUEST_ALLOWED = new Set([
  "/v1/compatibility",
  "/v1/identity",
  "/v1/me",
  "/v1/team/presence",
  "/v1/agents",
  "/v1/direct/threads",
  "/v1/channels",
  "/v1/channels/read",
  "/v1/channels/image",
  "/v1/agent-notification-levels",
]);
/** What the client says when it cannot read an answer, or when the connection fails. */
const UNREADABLE =
  /unsafe|cannot be read|could not be read|invalid response|timed out|timeout|connection|not connected|offline|replaced/iu;
const SECRET = /^\/v1\/admin\/(vault|providers|skills|host\/audit|password-managers|connectors|host\/provider)/u;

export function getRoutesFor(reads: string[]): Array<{ method: "GET" | "POST"; path: string }> {
  const gets = new Set(getRoutes());
  return reads.map((path) => ({ method: gets.has(path) ? "GET" : "POST", path }));
}

export async function sweep(
  world: World,
  who: string,
  role: RoleName,
  routes: Array<{ method: "GET" | "POST"; path: string }>,
): Promise<SweepResult> {
  const result: SweepResult = {
    total: routes.length,
    ok: 0,
    refused: 0,
    needInput: 0,
    unreadable: [],
    errors5xx: [],
    lostConnection: [],
    leaks: [],
    stillOnline: true,
    answers: {},
    messages: {},
  };
  const before = (await world.states(who)).length;
  for (const route of routes) {
    const answer = await world.ask(who, route.method, route.path, route.method === "POST" ? {} : null);
    const label = `${route.method} ${route.path}`;
    const status = answer.status ?? 0;
    result.answers[label] = status;
    if (status >= 200 && status < 300) {
      result.ok += 1;
      if (role === "guest" && !GUEST_ALLOWED.has(route.path)) result.leaks.push(label);
      if (role === "member" && SECRET.test(route.path)) result.leaks.push(label);
    } else if (status === 400) result.needInput += 1;
    else if (status >= 400 && status < 500) result.refused += 1;
    else if (status >= 500) result.errors5xx.push(`${label} ${status} ${answer.error ?? ""}`.trim());
    else if (answer.error && !answer.reference && !UNREADABLE.test(answer.error)) {
      // The client reports a refusal of the host (4xx) as a failed request with the text of the host.
      result.refused += 1;
      const text = answer.error.slice(0, 70);
      result.messages[text] = (result.messages[text] ?? 0) + 1;
      if (role === "owner" && text.startsWith("Invalid")) result.needInput += 1;
    } else result.unreadable.push(`${label}: ${answer.error ?? "no answer"} ${answer.reference ?? ""}`);
    const states = (await world.states(who)).slice(before).filter((state) => !state.startsWith("online"));
    if (states.length > 0) {
      result.lostConnection.push(`${label}: ${states.join(", ")}`);
      await world.online(who);
      result.stillOnline = false;
      break;
    }
  }
  const after = await world.ask(who, "GET", "/v1/compatibility");
  result.stillOnline = result.stillOnline && after.status === 200;
  return result;
}
