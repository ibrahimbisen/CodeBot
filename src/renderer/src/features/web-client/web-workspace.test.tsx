import { TEAM_CURRENT_CAPABILITIES } from "@codebot/contracts/team-protocol/current";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { mockAccountCatalogFetch } from "../../preview/mock-account-catalog";
import { createMockWebRuntime } from "../../preview/mock-web-runtime";
import { WebWorkspace } from "./WebWorkspace";
import type { WebRuntimeFactory } from "./web-client-context";

const SLOW_MS = 90_000;
const SETTINGS_PAGES = [
  "Providers",
  "Personality",
  "Agent defaults",
  "Memory",
  "Vault",
  "Browser profiles",
  "Members",
  "Sharing",
  "Permissions",
  "Audit log",
  "Storage",
  "Updates",
  "Import",
  "Transfer",
  "Experimental",
  "General",
];

const offersAll: WebRuntimeFactory = (...args) => {
  const runtime = createMockWebRuntime(...args);
  return {
    ...runtime,
    connect: async (host, options) => {
      await runtime.connect(host, options);
      return [...TEAM_CURRENT_CAPABILITIES];
    },
  };
};

async function openWebApp(createRuntime: WebRuntimeFactory) {
  render(() => (
    <WebWorkspace
      accountId="preview-account"
      accountEmail="you@example.com"
      accountName="Preview User"
      accountFetch={mockAccountCatalogFetch()}
      onSessionCheck={async () => undefined}
      onLogout={async () => undefined}
      createRuntime={createRuntime}
      appearance="system"
      onChangeAppearance={() => undefined}
    />
  ));
  await screen.findByRole("textbox", { name: "Message Chief" });
}

describe("the web app in a browser, without the desktop interface", () => {
  beforeEach(() => {
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
    localStorage.clear();
  });

  it("opens a chat and the Marketplace", { timeout: SLOW_MS }, async () => {
    expect("codebot" in window).toBe(false);
    await openWebApp(createMockWebRuntime);
    fireEvent.click(await screen.findByRole("button", { name: "Marketplace" }));
    expect(await screen.findByRole("heading", { name: "Apps" })).toBeInTheDocument();
  });

  it("opens each page of the left rail, also when the host does not answer", { timeout: SLOW_MS }, async () => {
    await openWebApp(offersAll);
    for (const name of ["Workflows", "Threads", "Schedule", "Usage", "Library", "Providers"]) {
      fireEvent.pointerDown(screen.getByRole("button", { name: "More" }), { button: 0, pointerType: "mouse" });
      fireEvent.pointerUp(await screen.findByRole("menuitem", { name }), { button: 0, pointerType: "mouse" });
      await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
      if (name !== "Workflows") expect(await screen.findByRole("heading", { name })).toBeInTheDocument();
    }
  });

  it("opens each page of the server settings, also when the host does not answer", { timeout: SLOW_MS }, async () => {
    await openWebApp(offersAll);
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    fireEvent.click(await screen.findByRole("button", { name: /Preview computer server settings/ }));
    await screen.findByRole("tab", { name: "General" });
    for (const name of SETTINGS_PAGES) {
      fireEvent.click(screen.getByRole("tab", { name }));
      expect(await screen.findByRole("heading", { name })).toBeInTheDocument();
    }
  });
});
