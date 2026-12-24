import type { ChannelSummary } from "@codebot/contracts/ipc";
import { isDynamicRecord } from "@codebot/contracts/runtime-values";
import { AGENT_TASKS_ROUTES } from "@codebot/contracts/team-protocol/agent-tasks-v1";
import { TEAM_CURRENT_CAPABILITIES } from "@codebot/contracts/team-protocol/current";
import { WORKFLOWS_ROUTES } from "@codebot/contracts/team-protocol/workflows-v1";
import type { TeamApiRequest } from "@codebot/team-client/team-api-requests";
import { configure, fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { mockAccountCatalogFetch } from "../../preview/mock-account-catalog";
import { createMockWebRuntime } from "../../preview/mock-web-runtime";
import { WebWorkspace } from "./WebWorkspace";
import type { WebRuntimeFactory } from "./web-client-context";

const SLOW_MS = 180_000;
const PAGE_LOAD_MS = 40_000;

configure({ asyncUtilTimeout: PAGE_LOAD_MS });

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

const GROUP_CHAT: ChannelSummary = {
  id: "launch-room",
  name: "Launch room",
  title: "",
  instructions: "",
  members: [{ agentId: "chief" }],
  leadAgentId: "chief",
  archived: false,
  revision: 1,
  createdAt: "2026-10-01T08:00:00.000Z",
  unreadCount: 0,
  activeTasks: 0,
  lastMessage: null,
};

function renderWebApp(createRuntime: WebRuntimeFactory) {
  return render(() => (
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
}

async function openWebApp(createRuntime: WebRuntimeFactory) {
  const view = renderWebApp(createRuntime);
  await screen.findByRole("textbox", { name: "Message Chief" });
  return view;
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

  it("shows nothing of a server after the access to it ended", { timeout: SLOW_MS }, async () => {
    const withGroupChat: WebRuntimeFactory = (...args) => {
      const runtime = offersAll(...args);
      const { channels } = runtime;
      if (!channels) throw new Error("The test host has no group chats.");
      return { ...runtime, channels: { ...channels, listChannels: async () => [GROUP_CHAT] } };
    };
    const view = await openWebApp(withGroupChat);
    expect(await screen.findByText("Launch room")).toBeInTheDocument();
    view.unmount();

    renderWebApp((...args) => ({ ...withGroupChat(...args), listHosts: async () => [] }));
    expect(await screen.findByRole("heading", { name: "Connect a server" })).toBeInTheDocument();
    expect(screen.queryByText("Launch room")).toBeNull();
    expect(screen.queryByText("Chief")).toBeNull();
  });

  it("says that the servers could not load, and loads them with Try again", { timeout: SLOW_MS }, async () => {
    let answers = false;
    renderWebApp((...args) => {
      const runtime = createMockWebRuntime(...args);
      return {
        ...runtime,
        listHosts: async () => {
          if (!answers) throw new Error("The account service does not answer.");
          return runtime.listHosts();
        },
      };
    });
    expect(await screen.findByRole("heading", { name: "Could not load your servers" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Create a hosted server" })).toBeNull();
    answers = true;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("textbox", { name: "Message Chief" })).toBeInTheDocument();
  });

  it("opens the forms of the + menu", { timeout: SLOW_MS }, async () => {
    await openWebApp(offersAll);
    const choose = async (name: string) => {
      fireEvent.pointerDown(await screen.findByRole("button", { name: "New agent, channel or folder" }), {
        button: 0,
        pointerType: "mouse",
      });
      fireEvent.pointerUp(await screen.findByRole("menuitem", { name }), { button: 0, pointerType: "mouse" });
      await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
    };
    await choose("New channel");
    expect(await screen.findByRole("heading", { name: "New group chat" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Close new channel" }));
    await waitFor(() => expect(screen.queryByRole("heading", { name: "New group chat" })).toBeNull());
    await choose("New agent");
    expect(await screen.findByRole("button", { name: "Create agent" })).toBeInTheDocument();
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

  it("says that a page could not load, and loads it with Try again", { timeout: SLOW_MS }, async () => {
    let answers = false;
    const asked: string[] = [];
    await openWebApp((...args) => {
      const runtime = offersAll(...args);
      const { admin } = runtime;
      if (!admin) throw new Error("The test host has no server requests.");
      const request: TeamApiRequest = async (method, path, decode, body) => {
        asked.push(path);
        if (path !== AGENT_TASKS_ROUTES.list || !answers) return admin.request(method, path, decode, body);
        const agentId = isDynamicRecord(body) ? body.agentId : undefined;
        return decode({ agentId, tasks: [], limit: 10 });
      };
      return { ...runtime, admin: { ...admin, request } };
    });
    fireEvent.click(screen.getByRole("button", { name: "Threads" }));
    expect(await screen.findByText("Threads could not load")).toBeInTheDocument();
    answers = true;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(screen.queryByText("Threads could not load")).toBeNull());

    fireEvent.click(screen.getByRole("button", { name: "Workflows" }));
    expect(await screen.findByText("Workflows could not load")).toBeInTheDocument();
    const before = asked.filter((path) => path === WORKFLOWS_ROUTES.list).length;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(asked.filter((path) => path === WORKFLOWS_ROUTES.list).length).toBeGreaterThan(before));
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
