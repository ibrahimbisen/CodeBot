import { chatVisualFramePageDocument, isChatVisualFramePageReady } from "@codebot/contracts/chat-visual";
import { createContext, createEffect, onSettled, untrack, useContext } from "solid-js";

export const PageFrameAddress = createContext<string | null>(null);

export interface PageFrameSource {
  src: () => string | undefined;
  srcdoc: () => string | undefined;
}

export function usePageFrame(
  frame: () => HTMLIFrameElement | undefined,
  html: () => string | undefined,
): PageFrameSource {
  const address = useContext(PageFrameAddress);
  if (address === null) return { src: () => undefined, srcdoc: html };
  onSettled(() => {
    const onMessage = (event: MessageEvent) => {
      const page = frame()?.contentWindow;
      const shown = untrack(html);
      if (!page || event.source !== page || shown === undefined || !isChatVisualFramePageReady(event.data)) return;
      page.postMessage(chatVisualFramePageDocument(shown), "*");
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  });
  createEffect(html, (next, before) => {
    const element = frame();
    if (element && next !== undefined && before !== undefined && next !== before) element.src = address;
  });
  return { src: () => (html() === undefined ? undefined : address), srcdoc: () => undefined };
}
