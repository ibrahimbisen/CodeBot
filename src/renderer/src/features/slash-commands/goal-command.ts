import { AGENT_GOAL_LIMITS, type AgentGoal, LOCAL_SERVER_ID, type SlashCommandEntry } from "@codebot/contracts/ipc";
import { createEffect, createMemo, createSignal } from "solid-js";

const GOAL_COMMAND = "goal";

const GOAL_COMMAND_TEXT = /^\/goal(?:\s+([\s\S]*))?$/iu;

export type GoalCommand =
  | { kind: "set"; text: string }
  | { kind: "stop" }
  | { kind: "clear" }
  | { kind: "max"; turns: number | null }
  | { kind: "show" };

export function goalCommandEntry(text: { description: string; argumentHint: string }): SlashCommandEntry {
  return {
    name: GOAL_COMMAND,
    description: text.description,
    argumentHint: text.argumentHint,
    aliases: [],
    source: "host",
    plugin: null,
    kind: "command",
    terminalOnly: false,
    screen: null,
  };
}

export function withGoalCommand(commands: readonly SlashCommandEntry[], entry: SlashCommandEntry): SlashCommandEntry[] {
  return [
    ...commands.filter((command) => command.name !== GOAL_COMMAND && !command.aliases.includes(GOAL_COMMAND)),
    entry,
  ];
}

function maxTurns(text: string): number | null {
  if (!/^\d{1,4}$/u.test(text)) return null;
  const turns = Number(text);
  return turns >= 1 && turns <= AGENT_GOAL_LIMITS.maxTurns ? turns : null;
}

export function goalCommand(text: string): GoalCommand | null {
  const match = GOAL_COMMAND_TEXT.exec(text.trim());
  if (!match) return null;
  const argument = (match[1] ?? "").trim();
  const lower = argument.toLowerCase();
  if (argument === "") return { kind: "show" };
  if (lower === "stop") return { kind: "stop" };
  if (lower === "clear" || lower === "off") return { kind: "clear" };
  const max = /^max\s+(\S+)$/iu.exec(argument);
  if (max) return { kind: "max", turns: maxTurns(max[1] ?? "") };
  return { kind: "set", text: argument.slice(0, AGENT_GOAL_LIMITS.text) };
}

export interface GoalTarget {
  agentId: string;
  serverId: string;
}

export function createAgentGoal(chat: () => GoalTarget | undefined) {
  const target = createMemo(chat, {
    equals: (left, right) => left?.agentId === right?.agentId && left?.serverId === right?.serverId,
  });
  const [goal, setGoal] = createSignal<AgentGoal | null>(null);
  let request = 0;
  createEffect(target, (current) => {
    const own = ++request;
    setGoal(null);
    if (!current || current.serverId !== LOCAL_SERVER_ID) return undefined;
    window.codebot.agent.getGoal({ agentId: current.agentId }, current.serverId).then(
      (loaded) => {
        if (own === request) setGoal(loaded);
      },
      () => {
        if (own === request) setGoal(null);
      },
    );
    return window.codebot.agent.onScopedEvent((scoped) => {
      if (
        scoped.serverId === current.serverId &&
        scoped.event.type === "goal-changed" &&
        scoped.event.agentId === current.agentId
      ) {
        request += 1;
        setGoal(scoped.event.goal);
      }
    });
  });
  const run = async (work: (current: GoalTarget) => Promise<AgentGoal | null | undefined>) => {
    const current = target();
    if (!current) return;
    const result = await work(current);
    if (result !== undefined && target() === current) {
      request += 1;
      setGoal(result);
    }
  };
  return {
    goal,
    available: () => target()?.serverId === LOCAL_SERVER_ID,
    set: (text: string, maxTurns?: number) =>
      run((current) =>
        window.codebot.agent.setGoal(
          { agentId: current.agentId, text, ...(maxTurns === undefined ? {} : { maxTurns }) },
          current.serverId,
        ),
      ),
    update: (maxTurns: number) =>
      run((current) => window.codebot.agent.updateGoal({ agentId: current.agentId, maxTurns }, current.serverId)),
    stop: () => run((current) => window.codebot.agent.stopGoal({ agentId: current.agentId }, current.serverId)),
    clear: () =>
      run(async (current) => {
        await window.codebot.agent.clearGoal({ agentId: current.agentId }, current.serverId);
        return null;
      }),
  };
}
