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
  (__SCRIPT__)(element);
  return null;
})()
