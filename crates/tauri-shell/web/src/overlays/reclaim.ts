// The shell closes a hidden overlay window after a while to give its memory back (crates/tauri-shell/src/overlays,
// `RECLAIM_QUERY`), but only when the page holds nothing the user would lose. The page answers here: text typed into
// a field and not sent (also in a chat that is closed now: its field keeps its value), or a microphone that records.

declare global {
  interface Window {
    __codebotOverlayReclaim?: () => void;
  }
}

type Invoke = (cmd: string, args?: unknown) => Promise<unknown>;
type Editable = HTMLInputElement | HTMLTextAreaElement | HTMLElement;

const TEXT_INPUTS = new Set(["", "text", "search", "email", "url", "tel", "password", "number"]);

const edited = new Set<Editable>();
const tracks = new Set<MediaStreamTrack>();

function editable(target: EventTarget | null): Editable | undefined {
  if (target instanceof HTMLTextAreaElement) return target;
  if (target instanceof HTMLInputElement) return TEXT_INPUTS.has(target.type) ? target : undefined;
  if (target instanceof HTMLElement && target.isContentEditable) return target;
  return undefined;
}

function text(element: Editable): string {
  return element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement
    ? element.value
    : (element.textContent ?? "");
}

/** Whether the page holds nothing to keep. */
export function pageHoldsNothing(): boolean {
  if (document.documentElement.hasAttribute("data-voice-in-use")) return false;
  for (const element of edited) {
    if (text(element).trim() !== "") return false;
  }
  for (const track of tracks) {
    if (track.readyState === "live") return false;
    tracks.delete(track);
  }
  return true;
}

export function installReclaim(invoke: Invoke | undefined): void {
  document.addEventListener(
    "input",
    (event) => {
      const element = editable(event.target);
      if (element) edited.add(element);
    },
    true,
  );
  const media: MediaDevices | undefined = navigator.mediaDevices;
  if (media?.getUserMedia) {
    const getUserMedia = media.getUserMedia.bind(media);
    media.getUserMedia = async (constraints) => {
      const stream = await getUserMedia(constraints);
      for (const track of stream.getTracks()) tracks.add(track);
      return stream;
    };
  }
  window.__codebotOverlayReclaim = () => {
    void invoke?.("ipc_invoke", { channel: "shell:overlays-reclaim", args: [{ clean: pageHoldsNothing() }] }).catch(
      () => undefined,
    );
  };
}
