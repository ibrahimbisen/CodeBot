import type { SlashCommandEntry } from "@codebot/contracts/ipc";

const PLAN_COMMAND = "plan";

const PLAN_COMMAND_TEXT = /^\/plan(?:\s+([\s\S]*))?$/iu;

export function planCommandEntry(text: { description: string; argumentHint: string }): SlashCommandEntry {
  return {
    name: PLAN_COMMAND,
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

export function withPlanCommand(commands: readonly SlashCommandEntry[], entry: SlashCommandEntry): SlashCommandEntry[] {
  return [
    ...commands.filter((command) => command.name !== PLAN_COMMAND && !command.aliases.includes(PLAN_COMMAND)),
    entry,
  ];
}

/** `/plan` gives `""` (toggle plan mode), `/plan <text>` gives the text to send in plan mode, other text gives null. */
export function planCommandText(text: string): string | null {
  const match = PLAN_COMMAND_TEXT.exec(text.trim());
  return match ? (match[1] ?? "").trim() : null;
}
