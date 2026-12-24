import { Button, RefreshCw, TriangleAlert } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { Show } from "solid-js";

export function LoadFailed(props: { title: string; description: string; onRetry?: (() => void) | undefined }) {
  const { t } = useText();
  return (
    <div class="file-list-message" role="alert">
      <TriangleAlert class="file-list-message-icon" data-tone="danger" aria-hidden="true" />
      <p class="file-list-message-title">{props.title}</p>
      <p class="file-list-message-description">{props.description}</p>
      <Show when={props.onRetry}>
        <Button type="button" size="sm" variant="secondary" onClick={() => props.onRetry?.()}>
          <RefreshCw class="files-button-icon" aria-hidden="true" />
          {t("common.tryAgain")}
        </Button>
      </Show>
    </div>
  );
}
