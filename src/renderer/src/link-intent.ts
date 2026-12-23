export type LinkIntent = "background-only" | "background-preferred";

const LINKS = "a.message-link, a.message-citation-ref, a.message-citation-mark";

let intent: LinkIntent | undefined;

export function takeLinkIntent(): LinkIntent | undefined {
  const taken = intent;
  intent = undefined;
  return taken;
}

function linkAt(event: MouseEvent): HTMLAnchorElement | null {
  return event.target instanceof Element ? event.target.closest<HTMLAnchorElement>(LINKS) : null;
}

export function watchLinkIntent(): () => void {
  const onAuxClick = (event: MouseEvent) => {
    const link = event.button === 1 ? linkAt(event) : null;
    if (!link) return;
    event.preventDefault();
    event.stopPropagation();
    intent = "background-only";
    link.click();
    intent = undefined;
  };
  const onClick = (event: MouseEvent) => {
    if (intent || !(event.metaKey || event.ctrlKey) || !linkAt(event)) return;
    intent = "background-preferred";
    setTimeout(() => {
      intent = undefined;
    });
  };
  window.addEventListener("auxclick", onAuxClick, true);
  window.addEventListener("click", onClick, true);
  return () => {
    window.removeEventListener("auxclick", onAuxClick, true);
    window.removeEventListener("click", onClick, true);
  };
}
