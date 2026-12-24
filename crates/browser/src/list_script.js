(() => {
  const point = __POINT__;
  let element = point ? document.elementFromPoint(point.x, point.y) : document.activeElement;
  for (;;) {
    const inside = point ? element?.shadowRoot?.elementFromPoint(point.x, point.y) : element?.shadowRoot?.activeElement;
    if (!inside || inside === element) break;
    element = inside;
  }
  if (element?.tagName === "IFRAME" || element?.tagName === "FRAME") {
    globalThis.__codebotClickFrame = element;
    const box = element.getBoundingClientRect();
    const style = getComputedStyle(element);
    return {
      frameLeft: box.left + element.clientLeft + (parseFloat(style.paddingLeft) || 0),
      frameTop: box.top + element.clientTop + (parseFloat(style.paddingTop) || 0),
    };
  }
  const list = element?.closest?.("select");
  if (!list || list.multiple || list.size > 1 || list.disabled || !CSS.supports("appearance", "base-select")) return null;
  const now = getComputedStyle(list);
  if (now.appearance === "base-select") return null;
  const mark = "data-list-shown";
  const root = list.getRootNode();
  const native = now.appearance !== "none";
  const kept = ["font", "color", "background-color", "border", "border-radius", "line-height", "letter-spacing", "text-align"]
    .map((name) => `${name}: ${now.getPropertyValue(name)} !important;`)
    .join(" ");
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(`
    [${mark}] { appearance: base-select !important; box-sizing: border-box !important; width: ${list.offsetWidth}px !important; height: ${list.offsetHeight}px !important; min-width: 0 !important; min-height: 0 !important; padding: ${native ? "0 2px 0 4px" : now.padding} !important; gap: 2px !important; align-items: center !important; overflow: hidden !important; white-space: nowrap !important; ${kept} }
    [${mark}]::picker(select) { appearance: base-select; box-sizing: border-box; min-width: ${list.offsetWidth}px; max-width: 95vw; max-height: min(340px, 90vh); overflow: auto; margin: 2px 0; padding: 4px; border: 1px solid color-mix(in srgb, CanvasText 25%, Canvas); border-radius: 6px; background: Canvas; color: CanvasText; font: 14px system-ui, sans-serif; text-align: start; box-shadow: 0 6px 24px rgb(0 0 0 / 0.25); }
    [${mark}]::picker-icon { ${native ? "font-size: 0.7em" : "display: none"}; }
    [${mark}] option { min-height: 0; padding: 4px 8px; border-radius: 4px; background: Canvas; color: CanvasText; font: inherit; font-weight: 400; }
    [${mark}] option:disabled { color: GrayText; }
    [${mark}] option:not(:disabled):is(:hover, :focus) { background: Highlight; color: HighlightText; }`);
  list.setAttribute(mark, "");
  root.adoptedStyleSheets = [...root.adoptedStyleSheets, sheet];
  const latest = performance.now() + 1500;
  let seen = false;
  const timer = setInterval(() => {
    const open = list.isConnected && list.matches(":open");
    seen ||= open;
    if (open || (!seen && list.isConnected && performance.now() < latest)) return;
    clearInterval(timer);
    list.removeAttribute(mark);
    root.adoptedStyleSheets = [...root.adoptedStyleSheets].filter((other) => other !== sheet);
  }, 100);
  return null;
})()
