import { type AdvancedFeatureSettings, DEFAULT_ADVANCED_FEATURES } from "@codebot/contracts/ipc";
import { ADVANCED_FEATURES_CAPABILITY } from "@codebot/contracts/team-protocol/advanced-features-v1";
import { createRoot, createSignal, flush } from "solid-js";
import { expect, it, vi } from "vitest";
import { createWebFeatureSwitches } from "./web-feature-switches";

function openSwitches(capabilities: readonly string[] = [ADVANCED_FEATURES_CAPABILITY]) {
  const answers: { serverId: string; answer: (settings: AdvancedFeatureSettings) => void; fail: () => void }[] = [];
  const [serverId, setServerId] = createSignal<string | undefined>("first");
  const [online, setOnline] = createSignal(true);
  const { switches, dispose } = createRoot((dispose) => ({
    dispose,
    switches: createWebFeatureSwitches({
      serverId,
      online,
      capabilities: () => capabilities,
      request: (id) => (_method, _path, decode) =>
        new Promise((resolve, reject) => {
          answers.push({
            serverId: id,
            answer: (settings) => resolve(decode(settings)),
            fail: () => reject(new Error("The server did not answer.")),
          });
        }),
    }),
  }));
  flush();
  return { answers, dispose, setOnline, setServerId, switches };
}

const withRoutines: AdvancedFeatureSettings = { ...DEFAULT_ADVANCED_FEATURES, routines: true };

it("waits for the switches of the server and keeps them while the server is offline", async () => {
  const { answers, dispose, setOnline, switches } = openSwitches();
  expect(switches.pending()).toBe(true);
  expect(switches.enabled("routines")).toBe(false);
  answers[0]?.answer(withRoutines);
  await vi.waitFor(() => expect(switches.enabled("routines")).toBe(true));
  expect(switches.pending()).toBe(false);
  expect(switches.enabled("channels")).toBe(false);
  setOnline(false);
  flush();
  expect(switches.enabled("routines")).toBe(true);
  expect(switches.pending()).toBe(false);
  dispose();
});

it("does not show the switches of one server on another server", async () => {
  const { answers, dispose, setServerId, switches } = openSwitches();
  answers[0]?.answer(withRoutines);
  await vi.waitFor(() => expect(switches.enabled("routines")).toBe(true));
  setServerId("second");
  flush();
  expect(answers.map(({ serverId }) => serverId)).toEqual(["first", "second"]);
  expect(switches.enabled("routines")).toBe(false);
  expect(switches.pending()).toBe(true);
  dispose();
});

it("keeps the features off when the server cannot tell its switches", async () => {
  const older = openSwitches([]);
  expect(older.answers).toEqual([]);
  expect(older.switches.pending()).toBe(false);
  expect(older.switches.enabled("routines")).toBe(false);
  older.dispose();
  const failing = openSwitches();
  failing.answers[0]?.fail();
  await vi.waitFor(() => expect(failing.switches.pending()).toBe(false));
  expect(failing.switches.enabled("routines")).toBe(false);
  failing.dispose();
});
