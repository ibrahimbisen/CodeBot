import type { AgentProfile } from "@codebot/ui/data";
import { createEffect, createRoot, createSignal, flush } from "solid-js";
import { expect, it } from "vitest";
import { createKeptAgent } from "./kept-agent";

function profile(values: Partial<AgentProfile>): AgentProfile {
  return {
    id: "gamma",
    threadId: "thread",
    name: "Gamma",
    title: "",
    description: "",
    preview: "",
    time: "",
    provider: "claude",
    model: "opus",
    reasoningEffort: "high",
    notifications: true,
    avatarSeed: "gamma",
    avatarHue: 0,
    avatarUrl: null,
    ...values,
  };
}

it("keeps the agent while its fields change, and changes it with the chat", () => {
  const [source, setSource] = createSignal<AgentProfile | undefined>(profile({ preview: "one", chatColor: "#3366ff" }));
  const ids: (string | undefined)[] = [];
  const previews: (string | undefined)[] = [];
  const { agent, dispose } = createRoot((dispose) => {
    const agent = createKeptAgent(source);
    createEffect(
      () => agent()?.id,
      (id) => void ids.push(id),
    );
    createEffect(
      () => agent()?.preview,
      (preview) => void previews.push(preview),
    );
    return { agent, dispose };
  });
  flush();
  const first = agent();
  setSource(profile({ preview: "two" }));
  flush();
  expect(ids).toEqual(["gamma"]);
  expect(previews).toEqual(["one", "two"]);
  expect(agent()).toBe(first);
  expect(agent()?.chatColor).toBeUndefined();
  setSource(profile({ id: "delta", name: "Delta", preview: "three" }));
  flush();
  expect(ids).toEqual(["gamma", "delta"]);
  expect(agent()?.name).toBe("Delta");
  expect(agent()).not.toBe(first);
  expect(first?.name).toBe("Gamma");
  setSource(undefined);
  flush();
  expect(ids).toEqual(["gamma", "delta", undefined]);
  expect(agent()).toBeUndefined();
  dispose();
});
