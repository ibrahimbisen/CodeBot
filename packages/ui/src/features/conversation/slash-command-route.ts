import {
  findSlashCommand,
  type SlashCommandEntry,
  type SlashCommandScreen,
  slashCommandInvocation,
} from "@codebot/contracts/ipc";

export type SlashCommandRoute = { kind: "screen"; screen: SlashCommandScreen } | { kind: "terminalOnly" };

/**
 * What the app does with a listed command before it sends the text: `/model` and the like open their screen (with the
 * send button too, not only from the menu), and a command of the provider's terminal is refused. `null` sends the text.
 */
export function slashCommandRoute(
  commands: readonly SlashCommandEntry[] | undefined,
  text: string,
): SlashCommandRoute | null {
  const invocation = slashCommandInvocation(text);
  const command = invocation ? findSlashCommand(commands ?? [], invocation.name) : undefined;
  if (!invocation || !command) return null;
  if (command.screen !== null)
    return invocation.argumentText === "" ? { kind: "screen", screen: command.screen } : null;
  return command.terminalOnly ? { kind: "terminalOnly" } : null;
}
