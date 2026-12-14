import type { SlashCommandEntry } from "@codebot/contracts/ipc";

const SCRIPTS_COMMAND = "scripts";

const SCRIPTS_COMMAND_TEXT = /^\/scripts\s*$/iu;

export function scriptsCommandEntry(text: { description: string }): SlashCommandEntry {
  return {
    name: SCRIPTS_COMMAND,
    description: text.description,
    argumentHint: "",
    aliases: [],
    source: "host",
    plugin: null,
    kind: "command",
    terminalOnly: false,
    screen: null,
  };
}

export function withScriptsCommand(
  commands: readonly SlashCommandEntry[],
  entry: SlashCommandEntry,
): SlashCommandEntry[] {
  return [
    ...commands.filter((command) => command.name !== SCRIPTS_COMMAND && !command.aliases.includes(SCRIPTS_COMMAND)),
    entry,
  ];
}

/** True when the text is the `/scripts` command, which opens the project scripts editor. */
export function isScriptsCommand(text: string): boolean {
  return SCRIPTS_COMMAND_TEXT.test(text.trim());
}
