import { ProviderLogo } from "@codebot/brand";
import { agentProviderName } from "@codebot/contracts/agent-providers";
import { Badge, IconButton, RefreshCw, SettingsSection } from "@codebot/ui";
import { AccountUsageWindowList } from "@codebot/ui/features/account/AccountUsageDetails";
import { useText } from "@codebot/ui/text";
import { createMemo, createSignal, For, onSettled, Show } from "solid-js";
import { useAllAccountsUsage } from "../../all-accounts-usage-preference";
import { useServers } from "../servers/servers-context";
import { type AllAccountsPort, createAllAccounts, type ServerGroup } from "./all-accounts";
import { type ListedAccount, otherServersWith, type PlacedAccount, signedInAccountCount } from "./all-accounts-model";

const CLOCK_MS = 30_000;

function allAccountsPort(): AllAccountsPort {
  return window.codebot;
}

export function AllAccountsSection(props: { port?: AllAccountsPort }) {
  const shown = useAllAccountsUsage();
  return (
    <Show when={shown()}>
      <AllAccountsList port={props.port ?? allAccountsPort()} />
    </Show>
  );
}

export function AllAccountsList(props: { port: AllAccountsPort }) {
  const text = useText();
  const { t } = text;
  const { servers } = useServers();
  const all = createAllAccounts(servers, props.port);
  const [now, setNow] = createSignal(Date.now());
  onSettled(() => {
    const clock = window.setInterval(() => setNow(Date.now()), CLOCK_MS);
    return () => window.clearInterval(clock);
  });
  const placed = createMemo((): PlacedAccount[] =>
    all
      .groups()
      .flatMap((group) => (group.reading?.accounts ?? []).map((account) => ({ serverId: group.id, account }))),
  );
  const alsoOn = (serverId: string, account: ListedAccount): string | null => {
    const others = new Set(otherServersWith(placed(), serverId, account));
    const names = all
      .groups()
      .filter((group) => others.has(group.id))
      .map((group) => group.name);
    return names.length ? t("usage.allAccounts.alsoOn", { servers: text.format.list(names) }) : null;
  };
  return (
    <SettingsSection
      class="all-accounts"
      title={t("usage.allAccounts.title")}
      description={t("usage.allAccounts.summary", {
        accounts: t("usage.allAccounts.count", { count: signedInAccountCount(placed()) }),
        servers: t("usage.allAccounts.servers", { count: all.groups().length }),
      })}
      actions={
        <IconButton
          size="icon-sm"
          variant="ghost"
          label={t("usage.allAccounts.refresh")}
          disabled={all.reading()}
          onClick={all.refresh}
        >
          <RefreshCw />
        </IconButton>
      }
    >
      <ul class="all-accounts-servers ui-card" aria-label={t("usage.allAccounts.serverList")}>
        <For each={all.groups()} keyed={(group) => group.id}>
          {(group) => <ServerAccountsGroup group={group()} now={now()} alsoOn={alsoOn} />}
        </For>
      </ul>
    </SettingsSection>
  );
}

function ServerAccountsGroup(props: {
  group: ServerGroup;
  now: number;
  alsoOn: (serverId: string, account: ListedAccount) => string | null;
}) {
  const { t } = useText();
  const accounts = () => props.group.reading?.accounts ?? [];
  const note = (): string | null => {
    const kept = accounts().length > 0;
    switch (props.group.status) {
      case "loading":
        return props.group.reading ? null : t("usage.allAccounts.loading");
      case "connecting":
        return t("usage.allAccounts.connecting");
      case "offline":
        return t(kept ? "usage.allAccounts.offlineKept" : "usage.allAccounts.offline");
      case "incompatible":
        return t("usage.allAccounts.incompatible");
      case "failed":
        return t(kept ? "usage.allAccounts.failedKept" : "usage.allAccounts.failed");
      case "ready":
        return kept ? null : t("usage.allAccounts.empty");
    }
  };
  return (
    <li class="all-accounts-server">
      <div class="all-accounts-server-header">
        <span class="all-accounts-server-name">{props.group.name}</span>
        <Show when={note()}>
          {(message) => (
            <span class="all-accounts-muted" role="status">
              {message()}
            </span>
          )}
        </Show>
      </div>
      <Show when={accounts().length > 0}>
        <ul class="all-accounts-list" aria-label={t("usage.allAccounts.onServer", { server: props.group.name })}>
          <For each={accounts()} keyed={(account) => account.key}>
            {(account) => (
              <AccountEntry account={account()} now={props.now} alsoOn={props.alsoOn(props.group.id, account())} />
            )}
          </For>
        </ul>
      </Show>
      <Show when={props.group.reading?.ownOnly}>
        <p class="all-accounts-muted">{t("usage.allAccounts.ownOnly")}</p>
      </Show>
      <Show when={props.group.reading?.outdated}>
        <p class="all-accounts-muted">{t("usage.allAccounts.outdated")}</p>
      </Show>
    </li>
  );
}

function AccountEntry(props: { account: ListedAccount; now: number; alsoOn: string | null }) {
  const { t } = useText();
  const provider = () => agentProviderName(props.account.provider);
  const badge = (): string | null => {
    if (props.account.state === "signed-out") return t("usage.allAccounts.signedOut");
    return props.account.state === "signed-in" || props.account.state === "failed"
      ? t("usage.allAccounts.signedIn")
      : null;
  };
  const age = (): string => {
    const readAt = props.account.readAt;
    if (readAt === null) return t("usage.allAccounts.readUnknown");
    const minutes = Math.max(0, Math.floor((props.now / 1_000 - readAt) / 60));
    if (minutes < 1) return t("usage.allAccounts.readNow");
    if (minutes < 60) return t("usage.allAccounts.readMinutes", { count: minutes });
    return t("usage.allAccounts.readHours", { count: Math.floor(minutes / 60) });
  };
  const reading = (): string => {
    if (props.account.windows.length > 0) {
      return props.account.state === "failed" || props.account.state === "unchecked"
        ? `${t("usage.allAccounts.readFailedKept")} ${age()}`
        : age();
    }
    switch (props.account.state) {
      case "signed-out":
        return t("usage.allAccounts.signInAgain");
      case "failed":
        return t("account.usage.readFailed");
      case "unchecked":
        return t("usage.allAccounts.unchecked");
      case "checking":
        return t("usage.allAccounts.checking");
      case "signed-in":
        return t("account.usage.notReported");
    }
  };
  return (
    <li class="all-accounts-account">
      <ProviderLogo provider={props.account.provider} class="all-accounts-logo" />
      <div class="all-accounts-copy">
        <span class="all-accounts-name">
          <span class="all-accounts-label">{props.account.name}</span>
          <Show when={badge()}>
            {(label) => (
              <Badge variant={props.account.state === "signed-out" ? "outline" : "success-light"}>{label()}</Badge>
            )}
          </Show>
        </span>
        <span class="all-accounts-muted">
          {props.account.name === provider() ? reading() : `${provider()} · ${reading()}`}
        </span>
        <Show when={props.alsoOn}>{(message) => <span class="all-accounts-muted">{message()}</span>}</Show>
      </div>
      <Show when={props.account.windows.length > 0}>
        <div class="all-accounts-windows">
          <AccountUsageWindowList windows={props.account.windows} now={props.now} measure="used" />
        </div>
      </Show>
    </li>
  );
}
