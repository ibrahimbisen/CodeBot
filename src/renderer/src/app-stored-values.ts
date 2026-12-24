import type { AgentMessage, AgentProfile } from "@codebot/ui/data";
import { createStore } from "solid-js";

type StoredValue = AgentProfile | AgentMessage;
type StoredSetter = (value: StoredValue) => void;

const storeSetters = new WeakMap<object, StoredSetter>();
const storedSources = new WeakMap<object, AgentMessage>();

function isAgentProfile(value: StoredValue): value is AgentProfile {
  return "avatarSeed" in value;
}

function replaceFields<T extends object>(current: T, next: T): void {
  for (const key of Object.keys(current)) {
    if (!Object.hasOwn(next, key)) Reflect.deleteProperty(current, key);
  }
  Object.assign(current, next);
}

export function createStoredProfile(value: AgentProfile): AgentProfile {
  const initial = Object.assign({}, value);
  const [store, setStore] = createStore(initial);
  storeSetters.set(store, (next) => {
    if (isAgentProfile(next)) {
      setStore((current) => {
        replaceFields(current, next);
      });
    }
  });
  return store;
}

export function createStoredMessage(value: AgentMessage): AgentMessage {
  const initial = Object.assign({}, value);
  const [store, setStore] = createStore(initial);
  storeSetters.set(store, (next) => {
    if (!isAgentProfile(next)) {
      setStore((current) => {
        replaceFields(current, next);
      });
    }
  });
  return store;
}

export function updateStored(store: StoredValue, value: StoredValue): void {
  storedSources.delete(store);
  storeSetters.get(store)?.(value);
}

export function isStoredFrom(store: AgentMessage, source: AgentMessage): boolean {
  return storedSources.get(store) === source;
}

export function setStoredSource(store: AgentMessage, source: AgentMessage): void {
  storedSources.set(store, source);
}
