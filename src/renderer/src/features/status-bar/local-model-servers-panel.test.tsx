import type { LocalModelServerCandidate, LocalModelServerStatus } from "@codebot/contracts/ipc";
import { LocalModelServersPanel } from "@codebot/ui/features/status-bar/LocalModelServersPanel";
import { fireEvent, render, screen, within } from "@solidjs/testing-library";
import { flush } from "solid-js";
import { describe, expect, it } from "vitest";
import { LOCAL_MODEL_SERVER_FIXTURES } from "../../preview/mock-local-model-servers";

function show(machines: readonly LocalModelServerStatus[], found: LocalModelServerCandidate[] = []) {
  render(() => (
    <LocalModelServersPanel
      machines={machines}
      refreshing={false}
      onRefresh={() => undefined}
      onSubmit={async () => undefined}
      onRemove={async () => undefined}
      onTest={async () => {
        throw new Error("not used");
      }}
      onScan={async () => found}
    />
  ));
}

function row(name: string): HTMLElement {
  const item = screen.getAllByRole("listitem").find((entry) => within(entry).queryByText(name));
  if (!item) throw new Error(`no row for ${name}`);
  return item;
}

describe("the page of the local model machines", () => {
  it("shows the GPU, the loaded models and the numbers of an online machine", () => {
    show(LOCAL_MODEL_SERVER_FIXTURES);
    const machine = within(row("DGX Spark 1"));
    expect(machine.getByText("NVIDIA GB10")).toBeTruthy();
    expect(machine.getByText("72%")).toBeTruthy();
    expect(machine.getByText("Qwen3-Coder-30B-A3B")).toBeTruthy();
    expect(machine.getByText("KV cache 41% · 3 running, 0 waiting")).toBeTruthy();
  });

  it("shows why a machine is offline and when it was online", () => {
    show(LOCAL_MODEL_SERVER_FIXTURES);
    const machine = within(row("DGX Spark 2"));
    expect(machine.getByText(/not reachable/)).toBeTruthy();
    expect(machine.getByText(/^Last online /)).toBeTruthy();
  });

  it("shows no status of a machine that is not checked", () => {
    const [first] = LOCAL_MODEL_SERVER_FIXTURES;
    if (!first) throw new Error("no machine");
    show([{ ...first, monitored: false, state: "off" }]);
    expect(screen.queryByText("NVIDIA GB10")).toBeNull();
  });

  it("marks a found machine that is saved", async () => {
    const [first] = LOCAL_MODEL_SERVER_FIXTURES;
    if (!first) throw new Error("no machine");
    const candidate = (name: string, baseUrl: string): LocalModelServerCandidate => ({
      id: name.toLowerCase(),
      name,
      baseUrl,
      kind: "vllm",
      version: null,
      needsKey: false,
      responseMs: null,
      models: [],
    });
    show([first], [candidate("Known", first.baseUrl), candidate("Fresh", "http://192.168.1.99:8000/v1")]);
    fireEvent.input(screen.getByRole("textbox"), { target: { value: "192.168.1.41" } });
    flush();
    fireEvent.click(screen.getByRole("button", { name: "Scan" }));
    expect(await screen.findByText("Added")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Add Known" })).toBeNull();
    expect(screen.getByRole("button", { name: "Add Fresh" })).toBeTruthy();
  });
});
