import {
  LOCAL_SERVER_ID,
  type SlashCommandEntry,
  type SlashCommandScreen,
  type SlashCommandsChanged,
} from "@codebot/contracts/ipc";
import { createEffect, createMemo, createSignal } from "solid-js";
import { openSlashScreen } from "./slash-screen-state";

export interface SlashCommandTarget {
  agentId: string;
  taskId?: string | undefined;
  serverId: string;
}

function slashCommandsAffect(change: SlashCommandsChanged, target: SlashCommandTarget): boolean {
  if (change.agentId === null) return true;
  return change.agentId === target.agentId && change.taskId === (target.taskId ?? null);
}

function createSlashCommands(chat: () => SlashCommandTarget | undefined) {
  const target = createMemo(chat, {
    equals: (left, right) =>
      left?.agentId === right?.agentId && left?.taskId === right?.taskId && left?.serverId === right?.serverId,
  });
  const [commands, setCommands] = createSignal<SlashCommandEntry[] | undefined>(undefined);
  let request = 0;
  const api = window.codebot?.slashCommands;
  const load = (current: SlashCommandTarget) => {
    const own = ++request;
    api
      .list(
        { agentId: current.agentId, ...(current.taskId === undefined ? {} : { taskId: current.taskId }) },
        current.serverId,
      )
      .then(
        (list) => {
          if (own === request) setCommands(list.commands);
        },
        () => {
          if (own === request) setCommands([]);
        },
      );
  };
  createEffect(target, (current) => {
    request += 1;
    if (!current || !api) {
      setCommands(undefined);
      return undefined;
    }
    load(current);
    if (current.serverId !== LOCAL_SERVER_ID) return undefined;
    return api.onChanged((change) => {
      if (slashCommandsAffect(change, current)) load(current);
    });
  });
  return commands;
}

export function createSlashCommandsFor(target: () => SlashCommandTarget | undefined) {
  const commands = createSlashCommands(target);
  const openScreen = (screen: SlashCommandScreen) => {
    const current = target();
    if (current)
      openSlashScreen({ screen, agentId: current.agentId, serverId: current.serverId, taskId: current.taskId });
  };
  return { commands, openScreen };
}
