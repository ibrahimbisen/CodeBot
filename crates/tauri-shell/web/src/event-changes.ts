import { isDynamicRecord } from "../../../../packages/contracts/src/runtime-values";
import { decodeBytes, type IpcRecord, type IpcValue } from "./ipc-bytes";

export class EventChangeError extends Error {}

const misfit = () => new EventChangeError("The app event change does not fit the last event.");

function record(value: IpcValue | undefined): IpcRecord {
  if (!isRecord(value)) throw misfit();
  return value;
}

function isRecord(value: IpcValue | undefined): value is IpcRecord {
  return typeof value === "object" && value !== null && !Array.isArray(value) && !(value instanceof Uint8Array);
}

function list(value: IpcValue | undefined): readonly IpcValue[] {
  if (!Array.isArray(value)) throw misfit();
  return value;
}

function present(value: IpcValue | undefined): IpcValue {
  if (value === undefined) throw misfit();
  return value;
}

function applyItems(before: readonly IpcValue[], parts: readonly IpcValue[]): IpcValue[] {
  const items: IpcValue[] = [];
  for (const part of parts) {
    if (Array.isArray(part)) {
      const [start, count] = part;
      if (typeof start !== "number" || typeof count !== "number") throw misfit();
      for (let index = start; index < start + count; index += 1) items.push(present(before[index]));
      continue;
    }
    const change = record(part);
    if (change.v !== undefined) items.push(change.v);
    else if (typeof change.i === "number") items.push(applyEventChange(before[change.i], present(change.p)));
    else throw misfit();
  }
  return items;
}

export function applyEventChange(before: IpcValue | undefined, input: IpcValue): IpcValue {
  if (input === null) return present(before);
  const change = record(input);
  if (change.v !== undefined) return change.v;
  if (typeof change.s === "string") {
    if (typeof before !== "string") throw misfit();
    return before + change.s;
  }
  if (change.a !== undefined) return applyItems(list(before), list(change.a));
  const fields = new Map(Object.entries(record(before)));
  for (const key of change.d === undefined ? [] : list(change.d)) fields.delete(String(key));
  for (const [key, item] of Object.entries(record(change.o))) fields.set(key, applyEventChange(fields.get(key), item));
  return Object.fromEntries(fields);
}

export class KeptEvents {
  readonly #values = new Map<string, IpcValue>();

  read(input: unknown): { channel: string; value: IpcValue } | null {
    if (!isDynamicRecord(input) || typeof input.keep !== "string" || typeof input.channel !== "string") return null;
    const { keep, channel, drop } = input;
    if (typeof drop === "string") this.#values.delete(drop);
    const value =
      "change" in input
        ? applyEventChange(this.#values.get(keep), decodeBytes(input.change))
        : decodeBytes(input.value);
    this.#values.set(keep, value);
    return { channel, value };
  }
}
