const MESSAGE = ".message-entry";
const KEY_LENGTH = 32;

interface SelectionEnd {
  node: Node;
  offset: number;
  message: Element | undefined;
  position: number;
  key: string;
}

interface KeptSelection {
  start: SelectionEnd;
  end: SelectionEnd;
  backwards: boolean;
}

let kept: KeptSelection | undefined;
const observer = new MutationObserver(restoreSelection);

document.addEventListener("selectionchange", keepSelection);

function messageOf(node: Node): Element | undefined {
  return (node instanceof Element ? node : node.parentElement)?.closest(MESSAGE) ?? undefined;
}

function selectionEnd(node: Node, offset: number, side: "start" | "end"): SelectionEnd {
  const message = messageOf(node);
  if (!message) return { node, offset, message, position: 0, key: "" };
  const before = document.createRange();
  before.selectNodeContents(message);
  before.setEnd(node, offset);
  const position = before.toString().length;
  const text = message.textContent ?? "";
  const key =
    side === "start"
      ? text.slice(position, position + KEY_LENGTH)
      : text.slice(Math.max(0, position - KEY_LENGTH), position);
  return { node, offset, message, position, key };
}

function keepSelection(): void {
  const selection = document.getSelection();
  observer.disconnect();
  kept = undefined;
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return;
  const range = selection.getRangeAt(0);
  const start = selectionEnd(range.startContainer, range.startOffset, "start");
  const end = selectionEnd(range.endContainer, range.endOffset, "end");
  if (!start.message && !end.message) return;
  const backwards = selection.anchorNode !== range.startContainer || selection.anchorOffset !== range.startOffset;
  kept = { start, end, backwards };
  for (const message of new Set([start.message, end.message]))
    if (message) observer.observe(message, { childList: true, characterData: true, subtree: true });
}

function lost(end: SelectionEnd, changed: ReadonlySet<Node>): boolean {
  return changed.has(end.node) || !end.node.isConnected;
}

function nearest(text: string, key: string, wanted: number): number | undefined {
  let best: number | undefined;
  for (let at = text.indexOf(key); at >= 0; at = text.indexOf(key, at + 1)) {
    if (best !== undefined && Math.abs(at - wanted) >= Math.abs(best - wanted)) break;
    best = at;
  }
  return best;
}

function findPosition(end: SelectionEnd, side: "start" | "end"): readonly [Node, number] | undefined {
  if (!end.message) return end.node.isConnected ? [end.node, end.offset] : undefined;
  if (!end.message.isConnected || !end.key) return undefined;
  const text = end.message.textContent ?? "";
  const shift = side === "start" ? 0 : end.key.length;
  const found = nearest(text, end.key, end.position - shift);
  if (found === undefined) return undefined;
  let left = found + shift;
  const nodes = document.createTreeWalker(end.message, NodeFilter.SHOW_TEXT);
  for (let node = nodes.nextNode(); node; node = nodes.nextNode()) {
    const length = node.textContent?.length ?? 0;
    if (side === "start" ? left < length : left <= length) return [node, left];
    left -= length;
  }
  return undefined;
}

function restoreSelection(records: MutationRecord[]): void {
  const current = kept;
  const selection = document.getSelection();
  if (!current || !selection) return;
  const changed = new Set(records.filter((record) => record.type === "characterData").map((record) => record.target));
  if (!lost(current.start, changed) && !lost(current.end, changed)) return;
  const start = findPosition(current.start, "start");
  const end = findPosition(current.end, "end");
  if (!start || !end) return;
  if (current.backwards) selection.setBaseAndExtent(...end, ...start);
  else selection.setBaseAndExtent(...start, ...end);
  keepSelection();
}
