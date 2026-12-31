(() => {
  const PASSWORD =
    /\b(pass ?(word|phrase|code|wd|wort)s?|pwd|kennwort|parola|sifre|contrasena|mot de passe|senha|wachtwoord)\d*\b/;
  const NOT_PASSWORD = /\b(e ?mail|user ?name|hint|ipucu)\b/;
  const PAYMENT =
    /\b(((credit|debit) ?)?card ?(number|num|no|pan|code|cvc|cvv|verification|security)|cc ?(number|num|no|cvc|cvv|csc)|(credit|debit) ?card|kredi karti|kart (no|numara\w*)|kartennummer|numero de (la )?(tarjeta|carte)|cv[cv]2?|csc|security ?code|guvenlik kodu|(card|payment) input)\b/;
  const CODE =
    /\b(t?otp|one ?time ?(pass ?code|password|code|pin)|(verification|authentication|authenticator|auth|sms|2fa|mfa|two factor|login) ?code|2fa|mfa|dogrulama kodu)\b/;
  const CARD_WORD = /\b(card|kart)\b/;
  const STORE_CARD = /\b(gift|library|loyalty) card( (number|num|no))?\b/g;
  const CARD_PART = /\b(exp|expiry|expires|expiration|month|year|mm|yy|yyyy|son kullanma|name|holder)\b/;
  const VALUE_TOKENS = ["current-password", "new-password", "one-time-code", "cc-number", "cc-csc"];
  const CARD = /^(?:4\d{12}(?:\d{3}){0,2}|5[1-5]\d{14}|2[2-7]\d{14}|3[47]\d{13}|35\d{14}|6(?:011|5\d\d)\d{12}|9792\d{12})$/;
  const PLAIN_TYPES = ["text", "tel", "number", "search"];
  const FIELDS = "input, textarea, select, [contenteditable=''], [contenteditable=true]";
  const COVER_MS = 30000;
  const MAX_VALUES = 100;

  const passwords = globalThis.__codebotPasswords ?? new WeakSet();
  globalThis.__codebotPasswords = passwords;

  const plain = (text) =>
    text
      .replace(/([a-z\d])([A-Z])/g, "$1 $2")
      .normalize("NFD")
      .replace(/\p{M}/gu, "")
      .replace(/ı/g, "i")
      .replace(/[^\p{L}\p{N}]+/gu, " ")
      .toLowerCase();
  const isField = (element) => ["input", "textarea", "select"].includes(element.localName);
  const rawValue = (element) => {
    if (element.localName === "select") return element.selectedOptions[0]?.text ?? "";
    return isField(element) ? String(element.value ?? "") : (element.textContent ?? "");
  };
  const isCard = (value) => {
    const digits = value.replace(/[\s.-]/g, "");
    if (!CARD.test(digits)) return false;
    let sum = 0;
    for (let index = 0; index < digits.length; index += 1) {
      const digit = Number(digits[digits.length - 1 - index]);
      const part = index % 2 ? digit * 2 : digit;
      sum += part > 9 ? part - 9 : part;
    }
    return sum % 10 === 0;
  };
  const codeBoxes = (field) => {
    const box = (other) =>
      other.maxLength === 1 && (other.type === "tel" || other.type === "number" || other.inputMode === "numeric");
    if (field.localName !== "input" || !box(field)) return [];
    const group = field.form ?? field.parentElement?.parentElement ?? field.parentElement;
    const boxes = group ? [...group.querySelectorAll("input")].filter(box) : [];
    return boxes.length >= 4 ? boxes : [];
  };
  const kindOf = (element) => {
    if (!element?.matches?.(FIELDS)) return "";
    const input = element.localName === "input";
    if (input && element.type === "password") passwords.add(element);
    if (passwords.has(element)) return "value";
    const tokens = (element.getAttribute("autocomplete") ?? "").toLowerCase().split(/\s+/);
    if (tokens.some((token) => VALUE_TOKENS.includes(token)) || isCard(rawValue(element))) return "value";
    if (tokens.some((token) => token.startsWith("cc-"))) return "part";
    if (input ? !PLAIN_TYPES.includes(element.type) : isField(element)) return "";
    if (codeBoxes(element).length) return "value";
    const labels = [...(element.labels ?? [])].map((label) => label.innerText);
    const hints = ["name", "id", "aria-label", "placeholder"]
      .map((key) => element.getAttribute(key))
      .concat(labels)
      .map((hint) => plain(hint ?? ""));
    if (hints.some((hint) => (CODE.test(hint) && !CARD_WORD.test(hint)) || (PASSWORD.test(hint) && !NOT_PASSWORD.test(hint))))
      return "value";
    if (!hints.some((hint) => PAYMENT.test(hint.replace(STORE_CARD, " ")))) return "";
    const value = rawValue(element).replace(/[\s.-]/g, "");
    return /\d{12}/.test(value) || (/^\d{3,}$/.test(value) && !hints.some((hint) => CARD_PART.test(hint))) ? "value" : "part";
  };
  const isSecret = (element) => kindOf(element) !== "";

  const everyRoot = () => {
    const found = [];
    const collect = (root, depth) => {
      if (!root || found.includes(root)) return;
      found.push(root);
      if (depth >= 8) return;
      for (const element of root.querySelectorAll("*")) {
        if (element.shadowRoot) collect(element.shadowRoot, depth + 1);
        if (element.localName !== "iframe" && element.localName !== "frame") continue;
        try {
          collect(element.contentDocument, depth + 1);
        } catch {}
      }
    };
    collect(document, 0);
    return found;
  };
  const roots = everyRoot();
  const filled = () => roots.flatMap((root) => [...root.querySelectorAll(FIELDS)].filter((element) => isSecret(element) && rawValue(element)));
  const readable = (element) => element.localName !== "input" || element.type !== "password";

  const literal = (text) => text.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&");
  const patternOf = (value) => {
    const digits = value.replace(/[\s.-]/g, "");
    if (/^\d{12,}$/.test(digits)) return new RegExp(`(?<!\\d)${[...digits].join("[\\s.\\-]*")}(?!\\d)`, "u");
    const text = value.trim().split(/\s+/).map(literal).join("\\s+");
    if (/^\d+$/.test(value.trim())) return new RegExp(`(?<!\\d)${text}(?!\\d)`, "u");
    return value.trim().length < 8 ? new RegExp(`(?<![\\p{L}\\p{N}])${text}(?![\\p{L}\\p{N}])`, "iu") : new RegExp(text, "iu");
  };
  const uncover = () => {
    for (const { element, had, saved } of globalThis.__codebotCovered ?? []) {
      for (const [property, value, priority] of saved)
        if (value) element.style.setProperty(property, value, priority);
        else element.style.removeProperty(property);
      if (!had && !element.getAttribute("style")) element.removeAttribute("style");
    }
    globalThis.__codebotCovered = [];
  };
  const cover = (values) => {
    uncover();
    const patterns = values.filter((value) => value.trim().length >= 3).map(patternOf);
    const shows = (text) => patterns.some((pattern) => pattern.test(text));
    const chosen = new Set(filled().filter(readable));
    if (patterns.length)
      for (const root of roots)
        for (const element of root.querySelectorAll("*")) {
          if (!element.style || ["script", "style", "title"].includes(element.localName)) continue;
          if (isField(element)) {
            if (readable(element) && shows(rawValue(element))) chosen.add(element);
            continue;
          }
          const small = element.childElementCount <= 24 ? (element.textContent ?? "") : "";
          if ((small.length <= 80 && shows(small)) || [...element.childNodes].some((node) => node.nodeType === 3 && shows(node.data)))
            chosen.add(element);
        }
    const covered = [];
    for (const element of chosen) {
      if (!element.style) continue;
      const styles =
        element.localName === "select" ? [["color", "transparent"], ["text-shadow", "none"]] : [["-webkit-text-security", "disc"]];
      covered.push({
        element,
        had: element.hasAttribute("style"),
        saved: styles.map(([property]) => [property, element.style.getPropertyValue(property), element.style.getPropertyPriority(property)]),
      });
      for (const [property, value] of styles) element.style.setProperty(property, value, "important");
    }
    globalThis.__codebotCovered = covered;
    if (covered.length)
      setTimeout(() => {
        if (globalThis.__codebotCovered === covered) uncover();
      }, COVER_MS);
    return covered.length;
  };

  globalThis.__codebotSecrets = { isSecret, filled: (element) => rawValue(element) !== "", cover, uncover };
  const secrets = filled().filter((element) => element.localName !== "select");
  const joined = secrets.map((element) =>
    codeBoxes(element)
      .map(rawValue)
      .join(""),
  );
  const values = secrets.filter((element) => kindOf(element) === "value").map((element) => rawValue(element).slice(0, 500));
  return {
    values: [...new Set(values)].slice(0, MAX_VALUES),
    codes: [...new Set(joined)].filter(Boolean),
    filled: secrets.length > 0,
    shown: secrets.some((element) => readable(element) && element.checkVisibility({ visibilityProperty: true })),
  };
})()
