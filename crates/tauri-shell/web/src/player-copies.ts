// Sounds and videos of the app (`codebot-attachment://file/<id>`, ...; src/features/protocols.rs) on Linux. WebKitGTK loads
// pictures and pages from these addresses, but a player there tells an error at once (WebKit bug 146351). So a player gets
// a copy of its file. The renderer keeps the address of the app: a read from the player gives that one.
import { APP_ADDRESS } from "./app-schemes";

/** The copy of a file stays in the memory, so a larger file cannot be played on Linux. */
const COPY_LIMIT = 64 * 1024 * 1024;

type Page = Window & typeof globalThis;

/** The address of a copy of the file, or `null` when it cannot be read or is too large. */
async function copyOf(page: Page, address: string): Promise<string | null> {
  try {
    const answer = await page.fetch(address);
    if (answer.ok && Number(answer.headers.get("content-length")) <= COPY_LIMIT)
      return page.URL.createObjectURL(await answer.blob());
    void answer.body?.cancel();
  } catch {}
  return null;
}

/** What a player shows: the address that the renderer gave, and the copy that the web view plays. */
interface PlayerFile {
  address: string;
  copy: { url: string | null };
  /** Until the player has its copy. */
  waiting?: Promise<void> | undefined;
}

/** Call once per page, before the renderer makes an element. Does nothing on other systems than Linux. */
export function installPlayerCopies(page: Page = window): void {
  if (!/Linux/u.test(page.navigator.userAgent)) return;
  const players = page.HTMLMediaElement.prototype;
  const { setAttribute, getAttribute, removeAttribute } = page.Element.prototype;
  const { play } = players;
  const files = new WeakMap<HTMLMediaElement, PlayerFile>();
  const free = (copy: PlayerFile["copy"]) => {
    if (copy.url) page.URL.revokeObjectURL(copy.url);
    copy.url = null;
  };
  const gone = new FinalizationRegistry(free);
  const drop = (player: HTMLMediaElement) => {
    const file = files.get(player);
    if (!file) return;
    files.delete(player);
    gone.unregister(file.copy);
    free(file.copy);
  };
  const give = (player: HTMLMediaElement, address: string) => {
    drop(player);
    if (!APP_ADDRESS.test(address)) return setAttribute.call(player, "src", address);
    const file: PlayerFile = { address, copy: { url: null } };
    files.set(player, file);
    gone.register(player, file.copy, file.copy);
    removeAttribute.call(player, "src");
    file.waiting = copyOf(page, address).then((url) => {
      file.copy.url = url;
      file.waiting = undefined;
      if (files.get(player) !== file) return free(file.copy);
      // Without the length WebKitGTK shows a player that waits as one that loads. The file is in the memory already.
      if (url && getAttribute.call(player, "preload") === "none") setAttribute.call(player, "preload", "metadata");
      setAttribute.call(player, "src", url ?? address);
    });
  };
  for (const name of ["src", "currentSrc"]) {
    const property = Object.getOwnPropertyDescriptor(players, name);
    const get = property?.get;
    if (!property || !get) continue;
    Object.defineProperty(players, name, {
      ...property,
      get(this: HTMLMediaElement) {
        return files.get(this)?.address ?? get.call(this);
      },
      ...(property.set && {
        set(this: HTMLMediaElement, value: string) {
          give(this, String(value));
        },
      }),
    });
  }
  players.setAttribute = function (name: string, value: string): void {
    if (name.toLowerCase() === "src") give(this, String(value));
    else setAttribute.call(this, name, value);
  };
  players.getAttribute = function (name: string): string | null {
    const file = name.toLowerCase() === "src" ? files.get(this) : undefined;
    return file?.address ?? getAttribute.call(this, name);
  };
  players.removeAttribute = function (name: string): void {
    if (name.toLowerCase() === "src") drop(this);
    removeAttribute.call(this, name);
  };
  players.play = function (): Promise<void> {
    const waiting = files.get(this)?.waiting;
    return waiting ? waiting.then(() => play.call(this)) : play.call(this);
  };
}
