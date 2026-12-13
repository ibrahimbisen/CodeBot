import type {
  MessagingConnection,
  MessagingDirectConnectResult,
  MessagingDirectInput,
  MessagingDirectProbe,
  MessagingDirectProbeResult,
} from "@codebot/contracts/ipc";
import type { DirectConnectControl } from "@codebot/ui/features/settings/DirectConnectForm";
import { SlackConnectDialog, SlackIntegrationPanel } from "@codebot/ui/features/settings/SlackIntegrationPanel";
import { TelegramConnectDialog } from "@codebot/ui/features/settings/TelegramIntegrationPanel";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";

const DISCORD_PROBE: MessagingDirectProbe = {
  botUserId: "77",
  botName: "home_bot",
  places: [
    { id: "1", name: "Home", kind: "server" },
    { id: "2", name: "Work", kind: "server" },
  ],
  place: null,
  missingScopes: [],
};

function control(
  probes: Array<MessagingDirectProbeResult | null>,
  connects: Array<MessagingDirectConnectResult | null> = [],
) {
  const probe = vi.fn(async (_input: MessagingDirectInput) => probes.shift() ?? null);
  const connect = vi.fn(async (_input: MessagingDirectInput) => connects.shift() ?? null);
  const direct: DirectConnectControl = { probe, connect };
  return { direct, probe, connect };
}

async function typeInto(label: string, value: string) {
  fireEvent.input(await screen.findByLabelText(label), { target: { value } });
}

function connection(overrides: Partial<MessagingConnection> = {}): MessagingConnection {
  return {
    workspaceId: "1",
    platform: "discord",
    enabled: true,
    state: "connected",
    workspaceName: "Home",
    botUserId: "77",
    missingScopes: [],
    retryAt: null,
    credentials: "saved",
    orchestratorAgentId: null,
    ...overrides,
  };
}

function discordDialog(direct: DirectConnectControl | undefined, onDirectConnected = vi.fn()) {
  render(() => (
    <SlackConnectDialog
      platform="discord"
      open
      connection={null}
      agents={[]}
      busy={false}
      onConnectWorkspace={vi.fn()}
      onAddOrchestrator={vi.fn()}
      direct={direct}
      onDirectConnected={onDirectConnected}
      onClose={vi.fn()}
    />
  ));
  return onDirectConnected;
}

describe("direct mode in the connect dialog", () => {
  it("checks the token of the user's own Discord bot, picks the server and connects", async () => {
    const t = control(
      [{ ok: true, probe: DISCORD_PROBE }],
      [{ ok: true, workspaceId: "2", workspaceName: "Work", missingScopes: [] }],
    );
    const onDirectConnected = discordDialog(t.direct);

    fireEvent.click(await screen.findByRole("button", { name: "Use my own bot" }));
    expect(await screen.findByText("Connect your own Discord bot")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Check" })).toBeDisabled();

    await typeInto("Bot token", "  discord-token  ");
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    await waitFor(() => expect(t.probe).toHaveBeenCalledWith({ platform: "discord", botToken: "discord-token" }));
    expect(await screen.findByText("The token works. The bot is home_bot.")).toBeInTheDocument();

    const server = screen.getByLabelText("Server");
    expect(server).toHaveValue("");
    expect(screen.getByRole("button", { name: "Connect" })).toBeDisabled();
    fireEvent.change(server, { target: { value: "2" } });
    await waitFor(() => expect(screen.getByRole("button", { name: "Connect" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));

    await waitFor(() =>
      expect(t.connect).toHaveBeenCalledWith({ platform: "discord", botToken: "discord-token", place: "2" }),
    );
    await waitFor(() => expect(onDirectConnected).toHaveBeenCalledWith("2"));
    expect(await screen.findByText("Connected. CodeBot is loading the connection.")).toBeInTheDocument();
    expect(screen.queryByLabelText("Bot token")).not.toBeInTheDocument();
  });

  it("says why the platform refused the token, and forgets the error when the token changes", async () => {
    const t = control([{ ok: false, code: "invalid_token", message: "Discord refused the bot token." }]);
    discordDialog(t.direct);
    fireEvent.click(await screen.findByRole("button", { name: "Use my own bot" }));
    await typeInto("Bot token", "wrong");
    fireEvent.click(screen.getByRole("button", { name: "Check" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("The platform did not accept the token. Copy it again, or make a new token.");
    expect(screen.getByLabelText("Bot token")).toHaveAttribute("aria-invalid", "true");
    expect(t.connect).not.toHaveBeenCalled();

    await typeInto("Bot token", "better");
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
  });

  it("shows the wait time when the platform limits the calls", async () => {
    const t = control([{ ok: false, code: "rate_limited", message: "Discord asked to wait 30 seconds." }]);
    discordDialog(t.direct);
    fireEvent.click(await screen.findByRole("button", { name: "Use my own bot" }));
    await typeInto("Bot token", "token");
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("The platform asked CodeBot to wait.");
    expect(alert).toHaveTextContent("Discord asked to wait 30 seconds.");
  });

  it("needs Slack's app-level token and connects the workspace of the token", async () => {
    const t = control(
      [
        {
          ok: true,
          probe: {
            botUserId: "U1",
            botName: "codebot",
            places: [{ id: "T1", name: "Acme", kind: "workspace" }],
            place: { id: "T1", name: "Acme", kind: "workspace" },
            missingScopes: ["files:write", "reactions:write"],
          },
        },
      ],
      [{ ok: true, workspaceId: "T1", workspaceName: "Acme", missingScopes: ["files:write"] }],
    );
    const onDirectConnected = vi.fn();
    render(() => (
      <SlackConnectDialog
        platform="slack"
        open
        connection={null}
        agents={[]}
        busy={false}
        onConnectWorkspace={vi.fn()}
        onAddOrchestrator={vi.fn()}
        direct={t.direct}
        onDirectConnected={onDirectConnected}
        onClose={vi.fn()}
      />
    ));
    fireEvent.click(await screen.findByRole("button", { name: "Use my own bot" }));
    expect(await screen.findByText("Connect your own Slack app")).toBeInTheDocument();
    await typeInto("Bot token", "xoxb-1");
    await typeInto("App-level token", "xapp-1");
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    await waitFor(() =>
      expect(t.probe).toHaveBeenCalledWith({ platform: "slack", botToken: "xoxb-1", appToken: "xapp-1" }),
    );
    expect(await screen.findByText("CodeBot connects to the workspace Acme.")).toBeInTheDocument();
    expect(
      screen.getByText(/The app does not have these scopes: files:write and reactions:write\./),
    ).toBeInTheDocument();
    expect(screen.queryByLabelText("Server")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    await waitFor(() =>
      expect(t.connect).toHaveBeenCalledWith({ platform: "slack", botToken: "xoxb-1", appToken: "xapp-1" }),
    );
    await waitFor(() => expect(onDirectConnected).toHaveBeenCalledWith("T1"));
  });

  it("goes back to the CodeBot app, and shows no direct mode without the control", async () => {
    const t = control([]);
    discordDialog(t.direct);
    fireEvent.click(await screen.findByRole("button", { name: "Use my own bot" }));
    fireEvent.click(await screen.findByRole("button", { name: "Back" }));
    expect(await screen.findByRole("button", { name: "Connect in Discord" })).toBeInTheDocument();
  });

  it("has no direct mode when the computer does not offer it", async () => {
    discordDialog(undefined);
    expect(await screen.findByRole("button", { name: "Connect in Discord" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Use my own bot" })).not.toBeInTheDocument();
  });

  it("finds a Telegram chat after the user wrote to the bot", async () => {
    const empty: MessagingDirectProbe = {
      botUserId: "9",
      botName: "my_bot",
      places: [],
      place: null,
      missingScopes: [],
    };
    const t = control(
      [
        { ok: true, probe: empty },
        { ok: true, probe: { ...empty, places: [{ id: "-100", name: "Family", kind: "group" }] } },
      ],
      [{ ok: true, workspaceId: "-100", workspaceName: "Family", missingScopes: [] }],
    );
    render(() => (
      <TelegramConnectDialog
        open
        start="chat"
        connections={[]}
        agents={[]}
        busy={false}
        onConnectChat={vi.fn(async () => true)}
        onAddOrchestrator={vi.fn()}
        direct={t.direct}
        onClose={vi.fn()}
      />
    ));
    fireEvent.click(await screen.findByRole("button", { name: "Use my own bot" }));
    expect(await screen.findByText("Connect your own Telegram bot")).toBeInTheDocument();
    await typeInto("Bot token", "123:abc");
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    expect(
      await screen.findByText(
        "The bot has no chat yet. Write to the bot, or add it to a group and write there. Then check again.",
      ),
    ).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Check again" }));
    await waitFor(() => expect(screen.getByLabelText("Chat")).toHaveValue("-100"));
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    await waitFor(() =>
      expect(t.connect).toHaveBeenCalledWith({ platform: "telegram", botToken: "123:abc", place: "-100" }),
    );
    expect(await screen.findByText("Connected. CodeBot is loading the connection.")).toBeInTheDocument();
  });
});

describe("direct connections in the panel", () => {
  const panel = (
    connections: MessagingConnection[],
    direct: DirectConnectControl | undefined,
    onReconnect = vi.fn(),
  ) => {
    render(() => (
      <SlackIntegrationPanel
        platform="discord"
        agents={[]}
        connections={connections}
        busy={false}
        onConnectWorkspace={vi.fn()}
        onDisconnectWorkspace={vi.fn()}
        onDisconnectAll={vi.fn()}
        onReconnect={onReconnect}
        onSetEnabled={vi.fn()}
        onAddOrchestrator={vi.fn()}
        direct={direct}
      />
    ));
    return onReconnect;
  };

  it("says that a direct connection runs without the service", async () => {
    panel([connection({ mode: "direct" })], undefined);
    expect(await screen.findByText("Your own bot. No message goes through the CodeBot service.")).toBeInTheDocument();
  });

  it("asks for a new token when the platform refused the token of a direct connection", async () => {
    const t = control([{ ok: true, probe: { ...DISCORD_PROBE, place: DISCORD_PROBE.places[0] ?? null } }]);
    const onReconnect = panel([connection({ mode: "direct", state: "invalid_token" })], t.direct);
    expect(
      await screen.findByText(
        "The platform does not accept the token of your bot now. Select Reconnect and type a new token.",
      ),
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Reconnect: Home" }));

    expect(await screen.findByText("Connect your own Discord bot")).toBeInTheDocument();
    expect(onReconnect).not.toHaveBeenCalled();
    await typeInto("Bot token", "new-token");
    fireEvent.click(screen.getByRole("button", { name: "Check" }));
    await waitFor(() =>
      expect(t.probe).toHaveBeenCalledWith({ platform: "discord", botToken: "new-token", place: "1" }),
    );
    await waitFor(() => expect(screen.getByLabelText("Server")).toHaveValue("1"));
  });

  it("restarts a relay connection as before", async () => {
    const t = control([]);
    const onReconnect = panel([connection({ state: "invalid_token" })], t.direct);
    fireEvent.click(await screen.findByRole("button", { name: "Reconnect: Home" }));
    expect(onReconnect).toHaveBeenCalledWith("1");
    expect(t.probe).not.toHaveBeenCalled();
  });
});
