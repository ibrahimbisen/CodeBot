import { AppLogo } from "@codebot/brand";
import { Button, buttonVariants, Download, ErrorReference, Heading, Link2, RefreshCw, Server, Text } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { UserErrorDetails } from "@codebot/user-errors";
import { Show } from "solid-js";

export function WebServersFailed(props: { failure: UserErrorDetails; onRetry: () => void }) {
  const { t } = useText();
  return (
    <section class="conversation-panel web-connect" aria-labelledby="web-servers-failed-title">
      <div class="web-connect-card">
        <div class="web-connect-header" role="alert">
          <AppLogo variant="production" class="web-connect-logo" />
          <Heading as="h2" size="lg" id="web-servers-failed-title">
            {t("webClient.notice.hostsFailed")}
          </Heading>
          <Text tone="muted">
            {props.failure.message === t("webClient.error.hostsFailed")
              ? t("webClient.notice.hostsFailedHint")
              : props.failure.message}
          </Text>
          <ErrorReference reference={props.failure.reference} />
        </div>
        <footer class="web-connect-actions">
          <Button onClick={() => props.onRetry()}>{t("common.tryAgain")}</Button>
        </footer>
      </div>
    </section>
  );
}

export function WebConnectComputer(props: {
  loading: boolean;
  onJoin: () => void;
  onCreateServer?: (() => void) | undefined;
  onRefresh: () => void;
}) {
  const { t } = useText();
  return (
    <section class="conversation-panel web-connect" aria-labelledby="web-connect-title">
      <div class="web-connect-card">
        <header class="web-connect-header">
          <AppLogo variant="production" class="web-connect-logo" />
          <Heading as="h2" size="lg" id="web-connect-title">
            {t("webClient.notice.connectComputer")}
          </Heading>
          <Text tone="muted">
            {props.onCreateServer ? t("webClient.connect.descriptionHosted") : t("webClient.connect.description")}
          </Text>
        </header>

        <Show when={props.onCreateServer}>
          {(createServer) => (
            <Button class="web-connect-hosted" onClick={() => createServer()()}>
              <Server aria-hidden="true" />
              {t("webClient.notice.createServer")}
            </Button>
          )}
        </Show>

        <ol class="web-connect-steps">
          <li>
            <span class="web-connect-step-number" aria-hidden="true">
              1
            </span>
            <Text>{t("webClient.connect.stepInstall")}</Text>
          </li>
          <li>
            <span class="web-connect-step-number" aria-hidden="true">
              2
            </span>
            <Text>{t("webClient.connect.stepSignIn")}</Text>
          </li>
          <li>
            <span class="web-connect-step-number" aria-hidden="true">
              3
            </span>
            <Text>{t("webClient.connect.stepRemote")}</Text>
          </li>
        </ol>

        <footer class="web-connect-actions">
          <div class="web-connect-primary-actions">
            <a
              class={`web-connect-download ${buttonVariants({ variant: props.onCreateServer ? "outline" : "default" })}`}
              href="/download"
              target="_blank"
              rel="noreferrer"
            >
              <Download aria-hidden="true" />
              {t("webClient.notice.download")}
            </a>
            <Button variant="outline" onClick={() => props.onJoin()}>
              <Link2 aria-hidden="true" />
              {t("webClient.notice.join")}
            </Button>
          </div>
          <Button
            class="web-connect-refresh"
            variant="ghost"
            size="sm"
            loading={props.loading}
            loadingLabel={t("webClient.notice.findingHosts")}
            onClick={() => props.onRefresh()}
          >
            <RefreshCw aria-hidden="true" />
            {t("webClient.notice.refreshHosts")}
          </Button>
        </footer>
      </div>
    </section>
  );
}
