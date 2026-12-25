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
  /** Routes that the host answers with "route not found" or "unsupported route". */
  unserved: string[];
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
  "/v1/team/people",
  "/v1/agent-notification-levels",
]);
const SECRET = /^\/v1\/admin\/(vault|providers|skills|host\/audit|password-managers|connectors|host\/provider)/u;

export function getRoutesFor(reads: string[]): Array<{ method: "GET" | "POST"; path: string }> {
  const gets = new Set(getRoutes());
  return reads.map((path) => ({ method: gets.has(path) ? "GET" : "POST", path }));
}

/** The client reports a 4xx answer of the host as a failed request with a reference like `host/404/team_api_error`. */
function statusOf(reference: string | undefined): number {
  const status = /^host\/(\d{3})\//u.exec(reference ?? "")?.[1];
  return status ? Number(status) : 0;
}

const UNSERVED = /^(Route not found\.|This computer does not know the request)/u;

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
    unserved: [],
  };
  const before = (await world.states(who)).length;
  for (const route of routes) {
    const answer = await world.ask(who, route.method, route.path, route.method === "POST" ? {} : null);
    const label = `${route.method} ${route.path}`;
    const status = answer.status ?? statusOf(answer.reference);
    result.answers[label] = status;
    if (answer.error && UNSERVED.test(answer.error)) result.unserved.push(route.path);
    if (status >= 200 && status < 300) {
      result.ok += 1;
      if (role === "guest" && !GUEST_ALLOWED.has(route.path)) result.leaks.push(label);
      if (role === "member" && SECRET.test(route.path)) result.leaks.push(label);
    } else if (status >= 400 && status < 500) {
      if (status === 400 && !UNSERVED.test(answer.error ?? "")) result.needInput += 1;
      else result.refused += 1;
      const text = (answer.error ?? "").slice(0, 70);
      result.messages[`${status} ${text}`] = (result.messages[`${status} ${text}`] ?? 0) + 1;
    } else if (status >= 500) result.errors5xx.push(`${label} ${status} ${answer.error ?? ""}`.trim());
    else if (!answer.reference && /^Invalid /u.test(answer.error ?? ""))
      result.needInput += 1; // the client checks the input
    else result.unreadable.push(`${label}: ${answer.error ?? "no answer"} ${answer.reference ?? ""}`);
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
