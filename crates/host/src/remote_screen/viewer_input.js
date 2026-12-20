const viewerInput = (() => {
  const BUTTON_BITS = [["left", 1], ["right", 2], ["middle", 4], ["back", 8], ["forward", 16]];
  const CSS_SHAPES = new Set(["default", "text", "pointer", "grab", "grabbing", "crosshair", "move", "ew-resize", "ns-resize", "nwse-resize", "nesw-resize", "col-resize", "row-resize", "not-allowed", "wait", "progress", "help", "all-scroll", "zoom-in", "zoom-out", "context-menu", "cell", "copy", "alias", "none"]);
  const COMMANDS = new Set(["MetaLeft", "MetaRight", "OSLeft", "OSRight"]);
  const MENU_KEYS = /^(F([1-9]|1[0-2])|Delete|Insert|PrintScreen|Escape|Tab)$/;
  const US_KEYS = { Minus: "-", Equal: "=", BracketLeft: "[", BracketRight: "]", Backslash: "\\", Semicolon: ";", Quote: "'", Backquote: "`", Comma: ",", Period: ".", Slash: "/" };
  const BEHIND_BYTES = 8192;
  const FOLLOW_AFTER_MS = 300;
  const MULTI_CLICK_MS = 500;
  const MULTI_CLICK_PIXELS = 5;
  const PINCH_WHEEL_PIXELS = 400;
  const LARGEST_CURSOR = 64;
  const PAN_EDGE = 20;
  const PAN_STEP = 18;
  const host = { known: false, platform: "", pointer: "video", moveBy: false, buttons: new Set(["left", "middle", "right"]), wheelSteps: false, pinch: "", secureAttention: false };
  const options = { control: true, macShortcuts: true, actualSize: false };
  const hostPointer = { state: "", x: 0, y: 0, shape: 0 };
  const shapes = new Map();
  const held = new Map();
  const baseKeys = new Map();
  const pan = { x: 0, y: 0, timer: 0, event: null };
  let sentButtons = 0;
  let lastAt = null;
  let lastClient = null;
  let lastLocalMove = -1e9;
  let inside = false;
  let waitingMove = null;
  let moveTimer = 0;
  let clicks = { button: "", time: 0, x: 0, y: 0, count: 0 };
  let armed = false;
  let lockRest = { x: 0, y: 0 };
  let pinch = { active: false, scale: 1 };
  let hintTimer = 0;
  let laidOut = "";
  let appliedCursor = "";

  const ghost = document.createElement("canvas");
  ghost.id = "host-pointer";
  Object.assign(ghost.style, { position: "absolute", left: "0", top: "0", pointerEvents: "none", display: "none", zIndex: "2" });
  document.body.appendChild(ghost);
  const hintBox = document.createElement("div");
  hintBox.id = "input-hint";
  Object.assign(hintBox.style, { position: "absolute", left: "50%", top: "16px", transform: "translateX(-50%)", padding: "6px 12px", borderRadius: "8px", background: "rgba(0,0,0,.72)", color: "#fff", pointerEvents: "none", display: "none", zIndex: "3", whiteSpace: "nowrap" });
  document.body.appendChild(hintBox);
  const hint = (text, ms) => {
    clearTimeout(hintTimer);
    hintBox.textContent = text;
    hintBox.style.display = text ? "block" : "none";
    if (text && ms) hintTimer = setTimeout(() => { hintBox.style.display = "none"; }, ms);
  };

  const locked = () => document.pointerLockElement === canvas;
  const foreignHost = () => host.known && host.platform !== "darwin";
  const remap = () => options.macShortcuts && MAC_CLIENT && foreignHost();
  const modifiers = (event) => {
    const control = event.ctrlKey || (remap() && event.metaKey);
    const meta = event.metaKey && !remap();
    return (event.altKey ? 1 : 0) | (control ? 2 : 0) | (meta ? 4 : 0) | (event.shiftKey ? 8 : 0);
  };
  const behind = () => Boolean(socket) && socket.readyState === WebSocket.OPEN && socket.bufferedAmount > BEHIND_BYTES;
  const flushMove = () => {
    clearTimeout(moveTimer);
    moveTimer = 0;
    if (!waitingMove) return;
    if (behind()) { moveTimer = setTimeout(flushMove, 4); return; }
    const move = waitingMove;
    waitingMove = null;
    send(move);
  };
  const sendMove = (message) => {
    if (!options.control) return;
    if (waitingMove && waitingMove.action === "moveBy" && message.action === "moveBy") {
      message.deltaX += waitingMove.deltaX;
      message.deltaY += waitingMove.deltaY;
    } else if (waitingMove && waitingMove.action !== message.action) send(waitingMove);
    waitingMove = null;
    if (behind()) {
      waitingMove = message;
      if (!moveTimer) moveTimer = setTimeout(flushMove, 4);
      return;
    }
    send(message);
  };
  const sendInput = (message) => {
    if (!options.control) return;
    if (waitingMove) { const move = waitingMove; waitingMove = null; send(move); }
    send(message);
  };

  const content = () => {
    const rect = canvas.getBoundingClientRect();
    if (!canvas.width || !canvas.height || rect.width <= 0 || rect.height <= 0) return null;
    const scale = Math.min(rect.width / canvas.width, rect.height / canvas.height);
    const width = canvas.width * scale;
    const height = canvas.height * scale;
    return { left: rect.left + (rect.width - width) / 2, top: rect.top + (rect.height - height) / 2, width, height };
  };
  const pointerMessage = (action, at, event, extra) =>
    Object.assign({ type: "pointer", action, x: at.x, y: at.y, button: "left", clickCount: 1, deltaX: 0, deltaY: 0, modifiers: modifiers(event) }, extra || {});
  const clickCount = (button, event) => {
    const now = performance.now();
    const near = Math.abs(event.clientX - clicks.x) <= MULTI_CLICK_PIXELS && Math.abs(event.clientY - clicks.y) <= MULTI_CLICK_PIXELS;
    const count = clicks.button === button && now - clicks.time <= MULTI_CLICK_MS && near ? (clicks.count % 3) + 1 : 1;
    clicks = { button, time: now, x: event.clientX, y: event.clientY, count };
    return count;
  };
  const syncButtons = (event, at) => {
    let want = 0;
    for (const [name, bit] of BUTTON_BITS) if ((event.buttons & bit) !== 0 && host.buttons.has(name)) want |= bit;
    if (want === sentButtons) return;
    for (const [name, bit] of BUTTON_BITS) {
      if (((want ^ sentButtons) & bit) === 0) continue;
      const down = (want & bit) !== 0;
      const count = down ? clickCount(name, event) : clicks.button === name ? clicks.count : 1;
      sendInput(pointerMessage(down ? "down" : "up", at, event, { button: name, clickCount: count }));
    }
    sentButtons = want;
  };
  const releaseButtons = () => {
    if (sentButtons === 0) return;
    const at = lastAt || { x: 0.5, y: 0.5 };
    for (const [name, bit] of BUTTON_BITS)
      if ((sentButtons & bit) !== 0) sendInput({ type: "pointer", action: "up", x: at.x, y: at.y, button: name, clickCount: 1, deltaX: 0, deltaY: 0, modifiers: 0 });
    sentButtons = 0;
  };
  const endPinch = () => {
    if (!pinch.active) return;
    pinch.active = false;
    const at = lastAt || { x: 0.5, y: 0.5 };
    if (host.pinch === "gesture") sendInput({ type: "pointer", action: "pinch", phase: "end", scale: 1, x: at.x, y: at.y, modifiers: 0 });
  };

  const noteLocal = (event) => {
    const at = point(event);
    if (!at) return null;
    lastAt = at;
    lastClient = { x: event.clientX, y: event.clientY };
    lastLocalMove = performance.now();
    inside = true;
    return at;
  };
  const moved = (event) => {
    if (locked()) {
      lockRest.x += event.movementX || 0;
      lockRest.y += event.movementY || 0;
      const deltaX = Math.trunc(lockRest.x);
      const deltaY = Math.trunc(lockRest.y);
      lockRest.x -= deltaX;
      lockRest.y -= deltaY;
      const at = lastAt || { x: 0.5, y: 0.5 };
      syncButtons(event, at);
      if (deltaX !== 0 || deltaY !== 0) sendMove({ type: "pointer", action: "moveBy", deltaX, deltaY, modifiers: modifiers(event) });
      return;
    }
    const at = noteLocal(event);
    if (!at) return;
    syncButtons(event, at);
    sendMove(pointerMessage("move", at, event));
    edgePan(event);
    showGhost();
  };
  const requestLock = () => {
    try {
      const asked = canvas.requestPointerLock({ unadjustedMovement: true });
      if (asked && typeof asked.catch === "function") asked.catch(() => { try { canvas.requestPointerLock(); } catch {} });
    } catch {
      try { canvas.requestPointerLock(); } catch { hint("This viewer cannot lock the pointer", 4000); }
    }
  };
  canvas.addEventListener("pointerdown", (event) => {
    if (!event.isPrimary) return;
    canvas.focus();
    event.preventDefault();
    if (armed && !locked() && host.moveBy && options.control) { armed = false; requestLock(); return; }
    try { canvas.setPointerCapture?.(event.pointerId); } catch {}
    if (locked()) { syncButtons(event, lastAt || { x: 0.5, y: 0.5 }); return; }
    const at = noteLocal(event);
    if (at) syncButtons(event, at);
  });
  canvas.addEventListener("pointerup", (event) => {
    if (!event.isPrimary) return;
    event.preventDefault();
    const at = locked() ? lastAt || { x: 0.5, y: 0.5 } : noteLocal(event);
    if (at) syncButtons(event, at);
  });
  canvas.addEventListener("pointermove", (event) => { if (event.isPrimary) moved(event); });
  canvas.addEventListener("pointercancel", () => releaseButtons());
  canvas.addEventListener("lostpointercapture", () => { if (!locked()) releaseButtons(); });
  canvas.addEventListener("pointerleave", () => { inside = false; showGhost(); });
  canvas.addEventListener("pointerenter", () => { inside = true; showGhost(); });
  for (const name of ["mousedown", "mouseup", "auxclick"])
    canvas.addEventListener(name, (event) => { if (event.button >= 1) event.preventDefault(); });
  canvas.addEventListener("contextmenu", (event) => event.preventDefault());
  canvas.addEventListener("wheel", (event) => {
    event.preventDefault();
    const at = locked() ? lastAt || { x: 0.5, y: 0.5 } : noteLocal(event);
    if (!at) return;
    const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? 400 : 1;
    const extra = { deltaX: event.deltaX * unit, deltaY: event.deltaY * unit };
    if (host.wheelSteps) {
      const steps = (delta, legacy) => {
        if (event.deltaMode === 1) return Math.sign(delta) * Math.max(1, Math.round(Math.abs(delta) / 3));
        if (legacy && Number.isInteger(legacy / 120) && Math.abs(delta) >= 50) return -legacy / 120;
        return 0;
      };
      const stepX = steps(event.deltaX, event.wheelDeltaX);
      const stepY = steps(event.deltaY, event.wheelDeltaY);
      if (stepX !== 0 || stepY !== 0) Object.assign(extra, { stepX, stepY });
    }
    sendInput(pointerMessage("wheel", at, event, extra));
  }, { passive: false });
  const pinched = (phase, event) => {
    event.preventDefault();
    if (!host.pinch) return;
    const at = (Number.isFinite(event.clientX) && Number.isFinite(event.clientY) && (event.clientX || event.clientY) ? point(event) : null) || lastAt || { x: 0.5, y: 0.5 };
    const scale = Number.isFinite(event.scale) && event.scale > 0 ? event.scale : 1;
    if (phase === "start") { endPinch(); pinch = { active: true, scale: 1 }; }
    if (!pinch.active) pinch = { active: true, scale: 1 };
    const ratio = phase === "start" ? 1 : scale / pinch.scale;
    pinch.scale = phase === "start" ? 1 : scale;
    if (host.pinch === "gesture") {
      sendInput({ type: "pointer", action: "pinch", phase, scale: ratio, x: at.x, y: at.y, modifiers: modifiers(event) });
    } else if (phase === "change" && ratio !== 1) {
      sendInput(pointerMessage("wheel", at, event, { deltaY: -Math.log(ratio) * PINCH_WHEEL_PIXELS, modifiers: modifiers(event) | 2 }));
    }
    if (phase === "end") pinch.active = false;
  };
  canvas.addEventListener("gesturestart", (event) => pinched("start", event));
  canvas.addEventListener("gesturechange", (event) => pinched("change", event));
  canvas.addEventListener("gestureend", (event) => pinched("end", event));

  const sendKey = (action, key, code, mods) => sendInput({ type: "key", action, key, code: code || "", modifiers: mods });
  const usKey = (code) => (/^Key[A-Z]$/.test(code) ? code.slice(3).toLowerCase() : /^Digit[0-9]$/.test(code) ? code.slice(5) : US_KEYS[code] || "");
  const outKey = (event) => {
    let key = event.key;
    let code = event.code;
    if (!MAC_CLIENT || !foreignHost()) return { key, code };
    if (COMMANDS.has(code)) {
      if (remap()) return { key: "Control", code: /Right$/.test(code) ? "ControlRight" : "ControlLeft" };
      return { key: "Meta", code: "MetaRight" };
    }
    if (remap() && event.altKey && !event.ctrlKey && !event.metaKey) {
      const composed = key === "Dead" || (key.length === 1 && key.charCodeAt(0) > 126);
      if (composed) key = baseKeys.get(code) || usKey(code) || key;
    }
    return { key, code };
  };
  const quickUps = [];
  const flushQuickUps = () => { for (const entry of quickUps.splice(0)) sendKey("up", entry.key, entry.code, entry.modifiers); };
  const release = (code) => { const entry = held.get(code); held.delete(code); if (entry) sendKey("up", entry.key, entry.code, entry.modifiers); };
  const releaseKeys = () => { flushQuickUps(); for (const code of [...held.keys()]) release(code); };
  const releaseAll = () => { releaseKeys(); releaseButtons(); endPinch(); };
  document.addEventListener("keydown", (event) => {
    flushQuickUps();
    if (locked() && event.code === "Escape") { event.preventDefault(); document.exitPointerLock(); return; }
    const optionKey = remap() && event.altKey && event.key === "Dead";
    if (!optionKey && (event.isComposing || event.key === "Dead" || event.key === "Process")) return;
    flushCopy();
    if (isPaste(event)) return;
    event.preventDefault();
    if (!event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey && event.key.length === 1) baseKeys.set(event.code, event.key);
    const mods = modifiers(event);
    const out = outKey(event);
    sendKey("down", out.key, out.code, mods);
    if (MAC_CLIENT && event.metaKey && !COMMANDS.has(event.code)) {
      quickUps.push({ key: out.key, code: out.code, modifiers: mods });
      setTimeout(flushQuickUps);
      return;
    }
    held.set(event.code, { key: out.key, code: out.code, modifiers: mods });
  });
  document.addEventListener("keyup", (event) => {
    flushQuickUps();
    const entry = held.get(event.code);
    if (!entry) return;
    event.preventDefault();
    if (MAC_CLIENT && COMMANDS.has(event.code)) for (const code of [...held.keys()]) if (!COMMANDS.has(code)) release(code);
    held.delete(event.code);
    sendKey("up", entry.key, entry.code, modifiers(event));
  });
  addEventListener("blur", releaseAll);
  document.addEventListener("visibilitychange", () => { if (document.visibilityState !== "visible") releaseAll(); });
  const pressKey = (name) => {
    if (!options.control) return;
    if (name === "windows") { sendKey("down", "Meta", "MetaRight", 4); sendKey("up", "Meta", "MetaRight", 0); return; }
    if (name === "secure-attention") { if (host.secureAttention) sendInput({ type: "key", action: "secureAttention" }); return; }
    if (typeof name === "string" && MENU_KEYS.test(name)) { sendKey("down", name, name, 0); sendKey("up", name, name, 0); }
  };

  const tellParent = () => {
    const update = { source: "codebot-moonlight", type: "viewer-input", sessionId: ID, known: host.known, platform: host.platform.slice(0, 32), pointer: host.pointer, relative: host.moveBy, locked: locked(), armed, secureAttention: host.secureAttention };
    try { parent.postMessage(update, "*"); } catch {}
  };
  document.addEventListener("pointerlockchange", () => {
    lockRest = { x: 0, y: 0 };
    if (locked()) hint("Press Esc to release the pointer", 4000);
    else { releaseButtons(); hint("The pointer is released", 1500); }
    applyCursor();
    showGhost();
    tellParent();
  });
  document.addEventListener("pointerlockerror", () => { hint("This viewer cannot lock the pointer", 4000); tellParent(); });

  const shapeScale = (shape) => {
    const area = content();
    if (!area || !shape.displayWidth) return 1;
    return Math.min(area.width / shape.displayWidth, LARGEST_CURSOR / Math.max(shape.width, shape.height));
  };
  const shapePicture = (shape, pixels) => {
    const picture = document.createElement("canvas");
    picture.width = Math.max(1, Math.round(shape.width * pixels));
    picture.height = Math.max(1, Math.round(shape.height * pixels));
    const draw = picture.getContext("2d");
    draw.imageSmoothingEnabled = pixels < 1;
    draw.drawImage(shape.source, 0, 0, picture.width, picture.height);
    return picture;
  };
  const cssOf = (shape) => {
    if (shape.name) return shape.name;
    if (!shape.source) return "default";
    const scale = shapeScale(shape);
    const key = scale.toFixed(3) + "@" + (devicePixelRatio || 1);
    if (shape.cssKey === key) return shape.css;
    const hotX = Math.min(Math.round(shape.hotX * scale), Math.max(0, Math.round(shape.width * scale) - 1));
    const hotY = Math.min(Math.round(shape.hotY * scale), Math.max(0, Math.round(shape.height * scale) - 1));
    const plain = "url(" + shapePicture(shape, scale).toDataURL("image/png") + ") " + hotX + " " + hotY + ", default";
    const dense = Math.min(3, Math.max(1, Math.round(devicePixelRatio || 1)));
    let css = plain;
    if (dense > 1) {
      const sharp = "image-set(url(" + shapePicture(shape, scale * dense).toDataURL("image/png") + ") " + dense + "x) " + hotX + " " + hotY + ", default";
      for (const candidate of [sharp, "-webkit-" + sharp]) if (typeof CSS !== "undefined" && CSS.supports && CSS.supports("cursor", candidate)) { css = candidate; break; }
    }
    shape.cssKey = key;
    shape.css = css;
    return css;
  };
  const applyCursor = () => {
    let cursor = "default";
    if (host.pointer === "viewer" && hostPointer.state) {
      const shape = shapes.get(hostPointer.shape);
      cursor = hostPointer.state === "hidden" ? "none" : shape ? cssOf(shape) : "default";
    }
    if (locked()) cursor = "none";
    if (appliedCursor === cursor) return;
    appliedCursor = cursor;
    canvas.dataset.cursor = cursor.startsWith("url(") || cursor.includes("image-set(") ? "picture:" + hostPointer.shape : cursor;
    canvas.style.cursor = cursor;
  };
  const foreign = () => {
    if (hostPointer.state !== "shown" || host.pointer !== "viewer") return false;
    if (locked() || !inside || !lastAt) return true;
    const quiet = performance.now() - lastLocalMove;
    if (quiet <= Math.max(FOLLOW_AFTER_MS, 2 * (stats.rtt || 0) + 100)) return false;
    const area = content();
    if (!area) return false;
    const shape = shapes.get(hostPointer.shape);
    const slack = Math.max(3, shape && shape.displayWidth ? (2 * area.width) / shape.displayWidth : 0);
    return Math.abs(hostPointer.x - lastAt.x) * area.width > slack || Math.abs(hostPointer.y - lastAt.y) * area.height > slack;
  };
  const drawArrow = (draw, size) => {
    draw.beginPath();
    for (const [x, y] of [[0, 0], [0, 0.82], [0.22, 0.62], [0.38, 1], [0.52, 0.94], [0.36, 0.58], [0.64, 0.58]]) draw.lineTo(x * size + 1, y * size + 1);
    draw.closePath();
    draw.fillStyle = "#000";
    draw.fill();
    draw.lineWidth = 1.5;
    draw.strokeStyle = "#fff";
    draw.stroke();
  };
  let ghostKey = "";
  const showGhost = () => {
    const area = content();
    const show = Boolean(area) && foreign();
    ghost.dataset.shown = show ? "1" : "0";
    if (!show) { ghost.style.display = "none"; return; }
    const shape = shapes.get(hostPointer.shape);
    const pictured = shape && shape.source;
    const scale = pictured ? shapeScale(shape) : 1;
    const dense = devicePixelRatio || 1;
    const width = pictured ? shape.width * scale : 18;
    const height = pictured ? shape.height * scale : 18;
    const key = hostPointer.shape + "@" + scale.toFixed(3) + "@" + dense + (pictured ? "p" : "a");
    if (ghostKey !== key) {
      ghostKey = key;
      ghost.width = Math.max(1, Math.round(width * dense));
      ghost.height = Math.max(1, Math.round(height * dense));
      ghost.style.width = width + "px";
      ghost.style.height = height + "px";
      const draw = ghost.getContext("2d");
      draw.clearRect(0, 0, ghost.width, ghost.height);
      if (pictured) { draw.imageSmoothingEnabled = scale * dense < 1; draw.drawImage(shape.source, 0, 0, ghost.width, ghost.height); }
      else drawArrow(draw, 16 * dense);
    }
    const hotX = pictured ? shape.hotX * scale : 1;
    const hotY = pictured ? shape.hotY * scale : 1;
    const left = area.left + hostPointer.x * area.width - hotX;
    const top = area.top + hostPointer.y * area.height - hotY;
    ghost.dataset.x = String(hostPointer.x);
    ghost.dataset.y = String(hostPointer.y);
    ghost.style.transform = "translate(" + left + "px," + top + "px)";
    ghost.style.display = "block";
  };
  const receiveShape = (message) => {
    const id = Number(message.id);
    if (!Number.isSafeInteger(id)) return;
    const shape = { name: typeof message.name === "string" && CSS_SHAPES.has(message.name) ? message.name : "", source: null, width: 0, height: 0, hotX: 0, hotY: 0, displayWidth: 0 };
    const width = Number(message.width);
    const height = Number(message.height);
    if (typeof message.rgba === "string" && width > 0 && height > 0 && width <= 256 && height <= 256) {
      try {
        const bytes = Uint8ClampedArray.from(atob(message.rgba), (character) => character.charCodeAt(0));
        if (bytes.length === width * height * 4) {
          const source = document.createElement("canvas");
          source.width = width;
          source.height = height;
          source.getContext("2d").putImageData(new ImageData(bytes, width, height), 0, 0);
          Object.assign(shape, { source, width, height, hotX: Number(message.hotX) || 0, hotY: Number(message.hotY) || 0, displayWidth: Number(message.displayWidth) || 0 });
        }
      } catch {}
    }
    if (!shape.name && !shape.source) return;
    shapes.set(id, shape);
    if (shapes.size > 64) shapes.delete(shapes.keys().next().value);
    ghostKey = "";
    applyCursor();
    showGhost();
  };
  const receiveAt = (message) => {
    if (!["shown", "hidden", "away"].includes(message.state)) return;
    hostPointer.state = message.state;
    hostPointer.x = Math.min(1, Math.max(0, Number(message.x) || 0));
    hostPointer.y = Math.min(1, Math.max(0, Number(message.y) || 0));
    hostPointer.shape = Number(message.shape) || 0;
    applyCursor();
    showGhost();
  };
  const receiveAbilities = (message) => {
    host.known = true;
    host.platform = typeof message.platform === "string" ? message.platform : "";
    host.pointer = message.pointer === "viewer" ? "viewer" : "video";
    host.moveBy = message.moveBy === true;
    host.buttons = new Set(Array.isArray(message.buttons) ? message.buttons.filter((name) => BUTTON_BITS.some(([known]) => known === name)) : ["left", "middle", "right"]);
    host.wheelSteps = message.wheelSteps === true;
    host.pinch = message.pinch === "gesture" || message.pinch === "wheel" ? message.pinch : "";
    host.secureAttention = message.secureAttention === true;
    if (host.pointer !== "viewer") { hostPointer.state = ""; shapes.clear(); }
    applyCursor();
    showGhost();
    tellParent();
  };

  const layout = () => {
    const dense = devicePixelRatio || 1;
    const key = options.actualSize && canvas.width ? [canvas.width, canvas.height, innerWidth, innerHeight, dense, pan.x, pan.y].join(",") : "fit";
    if (key === laidOut) return;
    laidOut = key;
    if (key === "fit") {
      for (const name of ["width", "height", "left", "top", "transform", "imageRendering"]) canvas.style[name] = "";
      canvas.dataset.layout = "fit";
    } else {
      const width = canvas.width / dense;
      const height = canvas.height / dense;
      const spare = (room, size) => Math.round(((room - size) / 2) * dense) / dense;
      pan.x = Math.min(Math.max(0, pan.x), Math.max(0, width - innerWidth));
      pan.y = Math.min(Math.max(0, pan.y), Math.max(0, height - innerHeight));
      Object.assign(canvas.style, { width: width + "px", height: height + "px", left: (width > innerWidth ? -pan.x : spare(innerWidth, width)) + "px", top: (height > innerHeight ? -pan.y : spare(innerHeight, height)) + "px", transform: "none", imageRendering: "pixelated" });
      canvas.dataset.layout = "actual";
    }
    for (const shape of shapes.values()) shape.cssKey = "";
    ghostKey = "";
    applyCursor();
    showGhost();
  };
  const panStep = () => {
    pan.timer = 0;
    const event = pan.event;
    if (!event || !options.actualSize || locked() || !inside) return;
    const push = (at, room) => (at < PAN_EDGE ? -PAN_STEP : at > room - PAN_EDGE ? PAN_STEP : 0);
    const before = [pan.x, pan.y];
    pan.x += push(event.clientX, innerWidth);
    pan.y += push(event.clientY, innerHeight);
    layout();
    if (before[0] === pan.x && before[1] === pan.y) return;
    const at = point(event);
    if (at) { lastAt = at; sendMove(pointerMessage("move", at, event)); }
    pan.timer = setTimeout(panStep, 16);
  };
  const edgePan = (event) => {
    if (!options.actualSize) return;
    pan.event = { clientX: event.clientX, clientY: event.clientY, altKey: event.altKey, ctrlKey: event.ctrlKey, metaKey: event.metaKey, shiftKey: event.shiftKey };
    if (!pan.timer) pan.timer = setTimeout(panStep, 16);
  };
  addEventListener("resize", layout);
  setInterval(() => { layout(); showGhost(); }, 100);

  addEventListener("message", (event) => {
    const data = event.data;
    if (event.source !== parent || !data || typeof data !== "object" || data.source !== "codebot-remote-desktop") return;
    if (data.type === "input-options") {
      const control = data.control !== false;
      const macShortcuts = data.macShortcuts !== false;
      if (!control || macShortcuts !== options.macShortcuts) releaseAll();
      if (!control && locked()) document.exitPointerLock();
      Object.assign(options, { control, macShortcuts, actualSize: data.actualSize === true });
      layout();
    } else if (data.type === "key") pressKey(data.key);
    else if (data.type === "pointer-lock") {
      if (!options.control || !host.moveBy) return;
      if (locked()) { document.exitPointerLock(); return; }
      armed = data.on !== false && !armed;
      hint(armed ? "Click the screen to lock the pointer" : "", armed ? 6000 : 0);
      tellParent();
    }
  });

  return {
    hello: () => ({ input: 2, pointer: true }),
    receive(message) {
      if (message.type === "input") receiveAbilities(message);
      else if (message.type === "pointerShape") receiveShape(message);
      else if (message.type === "pointerAt") receiveAt(message);
      else return false;
      return true;
    },
    closed() {
      held.clear();
      sentButtons = 0;
      waitingMove = null;
      pinch.active = false;
      armed = false;
      if (locked()) document.exitPointerLock();
    },
  };
})();
