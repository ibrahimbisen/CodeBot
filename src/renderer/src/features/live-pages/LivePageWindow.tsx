import { Toaster } from "@codebot/ui/toast";
import type { JSX } from "@solidjs/web";
import { createEffect, createSignal } from "solid-js";
import { LivePageView } from "./LivePageView";
import type { LivePageWindowTarget } from "./live-page-window";

export function LivePageWindow(props: { target: LivePageWindowTarget }): JSX.Element {
  const [name, setName] = createSignal("");
  createEffect(
    () => name() || props.target.name,
    (title) => {
      document.title = title;
    },
  );
  return (
    <main class="live-window">
      <LivePageView page={props.target} surface="window" onName={setName} />
      <Toaster />
    </main>
  );
}
