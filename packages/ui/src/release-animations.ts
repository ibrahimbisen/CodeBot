const SETTLE_MS = 1_000;

const installed = new WeakSet<Window & typeof globalThis>();

function holdsStyle(animation: Animation): boolean {
  const fill = animation.effect?.getTiming().fill;
  if (fill !== "forwards" && fill !== "both") return false;
  const target = animation.effect instanceof KeyframeEffect ? animation.effect.target : null;
  return target?.isConnected ?? false;
}

function release(animation: Animation): void {
  if (animation.playState === "running" || animation.playState === "paused" || holdsStyle(animation)) return;
  animation.cancel();
  animation.effect = null;
  animation.timeline = null;
}

function releaseWhenSpent(animation: Animation): void {
  const settle = () => setTimeout(release, SETTLE_MS, animation);
  animation.finished.then(settle, settle);
}

export function installAnimationRelease(view: Window & typeof globalThis = window): void {
  const prototype = view.Element?.prototype;
  if (!prototype?.animate || installed.has(view)) return;
  installed.add(view);
  const animate = prototype.animate;
  prototype.animate = function (...args) {
    const animation = animate.apply(this, args);
    releaseWhenSpent(animation);
    return animation;
  };
}
