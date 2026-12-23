import { Button, Monitor } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { Show } from "solid-js";

export function RemoteWindowEnded(props: {
  platform: "darwin" | "win32" | "linux";
  name: string;
  title: string;
  message: string;
  canRetry: boolean;
  onRetry: () => void;
  onClose: () => void;
}) {
  const { t } = useText();
  return (
    <main
      class={[
        "remote-desktop-workspace",
        `remote-desktop-workspace-${props.platform}`,
        "remote-desktop-workspace-visible",
      ]}
      aria-label={t("remoteDesktop.workspaceLabel")}
    >
      <header class="remote-desktop-header window-drag">
        <span class="remote-desktop-window-title">{props.name}</span>
      </header>
      <div class="remote-desktop-stage">
        <div class="remote-desktop-overlay" role="status">
          <span class="remote-desktop-empty-mark">
            <Monitor aria-hidden="true" />
          </span>
          <strong>{props.title}</strong>
          <span>{props.message}</span>
          <div class="remote-desktop-overlay-actions">
            <Show when={props.canRetry}>
              <Button variant="outline" type="button" onClick={() => props.onRetry()}>
                {t("common.tryAgain")}
              </Button>
            </Show>
            <Button variant="ghost" type="button" onClick={() => props.onClose()}>
              {t("common.close")}
            </Button>
          </div>
        </div>
      </div>
    </main>
  );
}
