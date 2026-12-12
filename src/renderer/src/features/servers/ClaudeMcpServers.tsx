import type { ClaudeMcpScope, ClaudeMcpServer } from "@codebot/contracts/ipc";
import {
  Badge,
  Button,
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemTitle,
  SettingsSection,
  Switch,
  Text,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createSignal, For, onSettled, Show } from "solid-js";
import type { ClaudeMcpTools } from "./mcp-server-tools";

const SCOPE_LABEL = {
  user: "mcp.claude.scope.user",
  local: "mcp.claude.scope.local",
  project: "mcp.claude.scope.project",
  plugin: "mcp.claude.scope.plugin",
} as const satisfies Record<ClaudeMcpScope, string>;

function where(server: ClaudeMcpServer): string {
  return server.plugin ?? server.project ?? "";
}

export function ClaudeMcpServers(props: { tools: ClaudeMcpTools }) {
  const { t, errorMessage } = useText();
  const [servers, setServers] = createSignal<readonly ClaudeMcpServer[]>([]);
  const [error, setError] = createSignal("");
  const [notice, setNotice] = createSignal("");
  const [busy, setBusy] = createSignal<string | null>(null);
  const [read, setRead] = createSignal(false);

  const run = async (key: string | null, work: () => Promise<void>) => {
    setBusy(key);
    setError("");
    setNotice("");
    try {
      await work();
    } catch (failure) {
      setError(errorMessage(failure, t("mcp.claude.loadFailed")));
    } finally {
      setBusy(null);
    }
  };

  onSettled(() => {
    void run(null, async () => {
      setServers(await props.tools.list());
      setRead(true);
    });
  });

  const toggle = (server: ClaudeMcpServer, enabled: boolean) =>
    void run(server.key, async () => {
      setServers(await props.tools.setEnabled(server.key, enabled));
    });

  const importServer = (server: ClaudeMcpServer) =>
    void run(server.key, async () => {
      await props.tools.importServer(server.key);
      setServers(await props.tools.list());
      setNotice(t("mcp.claude.imported", { name: server.name }));
    });

  const note = (server: ClaudeMcpServer) => {
    if (server.appServerWins) return t("mcp.claude.appWins");
    if (server.shadowed) return t("mcp.claude.shadowed");
    if (!server.approved && server.scope === "project") return t("mcp.claude.notApproved");
    return "";
  };

  return (
    <SettingsSection class="server-mcp-section" title={t("mcp.claude.title")}>
      <Text as="p" variant="body-sm" tone="muted">
        {t("mcp.claude.description")}
      </Text>
      <Show when={read() && servers().length === 0 && !error()}>
        <Text as="p" variant="body-sm" tone="muted">
          {t("mcp.claude.empty")}
        </Text>
      </Show>
      <Show when={servers().length > 0}>
        <ItemGroup class="settings-modal-card">
          <For each={servers()} keyed={(server) => server.key}>
            {(server) => (
              <Item class="settings-modal-row">
                <ItemContent>
                  <div class="server-mcp-row-title">
                    <ItemTitle>{server().name}</ItemTitle>
                    <Badge variant="outline">{t(SCOPE_LABEL[server().scope])}</Badge>
                    <Badge variant="outline">{server().transport}</Badge>
                  </div>
                  <ItemDescription class="server-mcp-row-text">
                    {[where(server()), server().target].filter(Boolean).join(" · ")}
                  </ItemDescription>
                  <Show when={[...server().env, ...server().headers].length > 0}>
                    <ItemDescription class="server-mcp-row-text">
                      {[...server().env, ...server().headers]
                        .map((pair) => t("mcp.claude.secret", { key: pair.key }))
                        .join(", ")}
                    </ItemDescription>
                  </Show>
                  <Show when={note(server())}>
                    {(text) => <ItemDescription class="server-mcp-row-text">{text()}</ItemDescription>}
                  </Show>
                </ItemContent>
                <ItemActions>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={!server().importable || server().appServerWins || busy() !== null}
                    title={server().importable ? undefined : t("mcp.claude.importDisabled")}
                    onClick={() => importServer(server())}
                  >
                    {t("mcp.claude.import")}
                  </Button>
                  <Switch
                    aria-label={t("mcp.claude.toggle", { name: server().name })}
                    checked={server().enabled}
                    disabled={busy() !== null}
                    onChange={(enabled) => toggle(server(), enabled)}
                  />
                </ItemActions>
              </Item>
            )}
          </For>
        </ItemGroup>
      </Show>
      <Show when={notice()}>
        <Text as="p" variant="body-sm" tone="muted" role="status">
          {notice()}
        </Text>
      </Show>
      <Show when={error()}>
        <Text as="p" variant="body-sm" tone="danger" role="alert">
          {error()}
        </Text>
      </Show>
    </SettingsSection>
  );
}
