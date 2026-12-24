() => {
  const FIELD =
    "textarea, input:not([type=checkbox]):not([type=radio]):not([type=button]):not([type=submit]):not([type=reset]):not([type=file]):not([type=image]):not([type=range]):not([type=color])";
  const listener = (event) => {
    if (event.defaultPrevented) return;
    event.preventDefault();
    const element = event.composedPath().find((node) => node instanceof Element);
    const field = element?.closest(FIELD) ?? null;
    const image = element?.closest("img");
    const selected =
      field && field.type !== "password"
        ? field.selectionEnd > field.selectionStart
        : !field && String(getSelection() ?? "").trim() !== "";
    globalThis.__codebotMenu = {
      link: String(element?.closest("a[href]")?.href ?? ""),
      image: String(image?.currentSrc || image?.src || ""),
      selection: selected,
      editable: field ? !field.readOnly && !field.disabled : element?.isContentEditable === true,
    };
  };
  globalThis.__codebotMenu = null;
  removeEventListener("contextmenu", globalThis.__codebotMenuListener);
  globalThis.__codebotMenuListener = listener;
  addEventListener("contextmenu", listener, { once: true });
}
