import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";
import { useSettings } from "../settings/settings-context";
import { LivePagePicker } from "./LivePagePicker";
import { LivePageView } from "./LivePageView";

export interface PanelLivePage {
  path: string;
  name: string;
}

export default function LivePagePanel(props: {
  page: PanelLivePage | null;
  suspended: boolean;
  resizer?: JSX.Element;
  onPageChange: (page: PanelLivePage | null) => void;
}): JSX.Element {
  const { t } = useText();
  const settings = useSettings();
  const signIn = (button: HTMLElement) => settings.openAppSettings(button, "cloud-sync");
  return (
    <aside id="live-page-panel" class="browser-panel live-panel" aria-label={t("conversation.sidePanel.pane.livePage")}>
      {props.resizer}
      <Show
        when={props.page?.path}
        keyed
        fallback={
          <LivePagePicker
            onPick={(page) => props.onPageChange({ path: page.path, name: page.name })}
            onSignIn={signIn}
          />
        }
      >
        {(path) => (
          <LivePageView
            page={{ path, name: props.page?.name ?? path }}
            surface="panel"
            suspended={props.suspended}
            onBack={() => props.onPageChange(null)}
            onSignIn={signIn}
            onName={(name) => {
              if (props.page?.path === path && props.page.name !== name) props.onPageChange({ path, name });
            }}
          />
        )}
      </Show>
    </aside>
  );
}
