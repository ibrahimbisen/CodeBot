// The app's own addresses for pictures and files (`codebot-attachment://file/<id>`, `codebot-avatar://agent/<id>`, ...;
// src/features/protocols.rs) on Windows. WKWebView and WebKitGTK load them as they are. WebView2 cannot: it serves an
// app scheme at `http://<scheme>.localhost/<host>/<path>` only, so every picture of the app was broken there.
//
// The renderer keeps the `codebot-*://` form everywhere (it compares and stores these addresses). Only the web view
// gets the other form: it is written where an address goes into an element or into `fetch`, and a read from the
// element gives the `codebot-*://` form back.

/** The schemes of `SCHEMES` in src/features/protocols.rs (a Rust test compares the two lists). */
export const APP_SCHEMES = [
  "codebot-attachment",
  "codebot-remote-attachment",
  "codebot-avatar",
  "codebot-remote-avatar",
  "codebot-server-logo",
  "codebot-remote-server-logo",
  "codebot-visual",
  "codebot-remote-visual",
] as const;

export const APP_ADDRESS = new RegExp(`^(${APP_SCHEMES.join("|")})://`, "u");
const WEB_VIEW_ADDRESS = new RegExp(`^http://(${APP_SCHEMES.join("|")})\\.localhost/`, "u");

/** `codebot-x://host/path` as WebView2 loads it; any other address as it is. */
export function webViewAddress(url: string): string {
  return url.replace(APP_ADDRESS, "http://$1.localhost/");
}

/** The reverse of [`webViewAddress`]. */
export function appAddress(url: string): string {
  return url.replace(WEB_VIEW_ADDRESS, "$1://");
}

/** The attributes of the elements that load a picture, a video, a sound or a page. */
const ADDRESS_ATTRIBUTES = new Set(["src", "poster", "data"]);

function mapProperty(prototype: HTMLElement, name: string): void {
  const property = Object.getOwnPropertyDescriptor(prototype, name);
  const get = property?.get;
  if (!property || !get) return;
  const set = property.set;
  Object.defineProperty(prototype, name, {
    ...property,
    get() {
      return appAddress(String(get.call(this)));
    },
    ...(set && {
      set(value: string) {
        set.call(this, webViewAddress(String(value)));
      },
    }),
  });
}

/** Call once per page, before the renderer makes an element. Does nothing on other systems than Windows. */
export function installAppSchemes(page: Window & typeof globalThis = window): void {
  if (!/Windows/u.test(page.navigator.userAgent)) return;
  for (const [element, names] of [
    [page.HTMLImageElement, ["src", "currentSrc"]],
    [page.HTMLMediaElement, ["src", "currentSrc"]],
    [page.HTMLSourceElement, ["src"]],
    [page.HTMLIFrameElement, ["src"]],
    [page.HTMLEmbedElement, ["src"]],
    [page.HTMLVideoElement, ["poster"]],
    [page.HTMLObjectElement, ["data"]],
  ] as const) {
    for (const name of names) mapProperty(element.prototype, name);
  }
  const { setAttribute, getAttribute } = page.Element.prototype;
  page.Element.prototype.setAttribute = function (name: string, value: string): void {
    const address = ADDRESS_ATTRIBUTES.has(name.toLowerCase()) && typeof value === "string";
    setAttribute.call(this, name, address ? webViewAddress(value) : value);
  };
  page.Element.prototype.getAttribute = function (name: string): string | null {
    const value = getAttribute.call(this, name);
    return value === null ? null : appAddress(value);
  };
  const load = page.fetch.bind(page);
  page.fetch = (input, init) => {
    if (typeof input === "string") return load(webViewAddress(input), init);
    if (input instanceof URL) return load(webViewAddress(input.href), init);
    return load(input, init);
  };
}
