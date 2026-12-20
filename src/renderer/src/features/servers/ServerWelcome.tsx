import type { ServerSummary, TeamPresenceSnapshot } from "@codebot/contracts/ipc";
import { useText } from "@codebot/ui/text";
import { Show } from "solid-js";
import { ownerNameOf } from "./server-owner-names";

export function joinedServer(server: ServerSummary | null | undefined): boolean {
  return server?.kind === "remote" && !server.thisComputer && (server.role === "member" || server.role === "admin");
}

export function ServerWelcome(props: {
  server: ServerSummary;
  presence: TeamPresenceSnapshot;
  nothingShared: boolean;
}) {
  const { t } = useText();
  const owner = () => ownerNameOf(props.presence);
  const role = () => t(props.server.role === "admin" ? "server.role.admin" : "server.role.member");
  return (
    <section class="server-welcome" aria-labelledby="server-welcome-title">
      <h2 id="server-welcome-title" class="server-welcome-title">
        <Show when={owner()} fallback={t("server.welcome.titleNoOwner", { server: props.server.name })}>
          {(name) => t("server.welcome.title", { server: props.server.name, owner: name() })}
        </Show>
      </h2>
      <p class="server-welcome-role">{t("server.welcome.role", { role: role() })}</p>
      <ul class="server-welcome-list">
        <li>{t("server.welcome.canAgents")}</li>
        <li>{t("server.welcome.canShared")}</li>
        <Show when={props.server.role === "admin"}>
          <li>{t("server.welcome.canAdmin")}</li>
        </Show>
      </ul>
      <Show when={props.nothingShared}>
        <p class="server-welcome-empty">{t("server.welcome.nothingShared")}</p>
      </Show>
    </section>
  );
}
