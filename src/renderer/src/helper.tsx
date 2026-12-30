import { installPointerFocusGuard } from "@codebot/ui/pointer-focus";
import { installAnimationRelease } from "@codebot/ui/release-animations";
import "./dev-worktree";
import "./motion-preference";

interface HelperSurface {
  mountHelperSurface(root: HTMLElement, query: URLSearchParams): void;
}

const SURFACES: Readonly<Record<string, () => Promise<HelperSurface>>> = {
  "dynamic-island": () => import("./features/dynamic-island/dynamic-island-window"),
  "agent-dock": () => import("./features/agent-dock/agent-dock-window"),
  "browser-dock": () => import("./helper-surfaces"),
  "computer-use-highlight": () => import("./helper-surfaces"),
  "computer-use-permission-help": () => import("./helper-surfaces"),
};

const root = document.getElementById("root");

if (!root) {
  throw new Error("Renderer root element was not found.");
}

installPointerFocusGuard();
installAnimationRelease();

const query = new URLSearchParams(window.location.search);
const surface = query.get("surface");
if (surface) document.documentElement.dataset.surface = surface;
const load = surface !== null && Object.hasOwn(SURFACES, surface) ? SURFACES[surface] : undefined;
if (!load) throw new Error(`Unknown helper surface: ${String(surface)}.`);
void load().then((module) => module.mountHelperSurface(root, query));
