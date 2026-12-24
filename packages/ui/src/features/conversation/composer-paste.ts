const LINE_BREAKERS = "address, article, blockquote, div, h1, h2, h3, h4, h5, h6, li, p, pre, section, tr";
const PICTURE_NAME = /^\S.*\.(?:avif|bmp|gif|heic|jpe?g|png|svg|tiff?|webp)$/iu;
const ONE_ADDRESS = /^(?:https?|file|data):\S+$/iu;

export interface PasteContent {
  text: string;
  files: File[];
}

function clipboardFiles(clipboard: DataTransfer): File[] {
  if (clipboard.files.length > 0) return Array.from(clipboard.files);
  return Array.from(clipboard.items).flatMap((item) => {
    const file = item.kind === "file" ? item.getAsFile() : null;
    return file ? [file] : [];
  });
}

function htmlText(html: string): string {
  const body = new DOMParser().parseFromString(html, "text/html").body;
  for (const element of body.querySelectorAll("script, style, template")) element.remove();
  for (const cell of body.querySelectorAll("td + td, th + td, th + th, td + th")) cell.prepend("\t");
  for (const element of body.querySelectorAll("br")) element.replaceWith("\n");
  for (const element of body.querySelectorAll(LINE_BREAKERS)) element.append("\n");
  return (body.textContent ?? "").replace(/\n{3,}/gu, "\n\n").trim();
}

function namesThePicture(text: string): boolean {
  const line = text.trim();
  return !line.includes("\n") && (ONE_ADDRESS.test(line) || PICTURE_NAME.test(line));
}

export function pasteContent(clipboard: DataTransfer): PasteContent {
  const files = clipboardFiles(clipboard);
  const plain = clipboard.getData("text/plain");
  const html = plain.trim() ? "" : clipboard.getData("text/html");
  const text = plain.trim() || !html ? plain : htmlText(html);
  if (files.length === 0) return { text, files };
  const pictureOfText = files.every((file) => file.type.startsWith("image/")) && text.trim() && !namesThePicture(text);
  return pictureOfText ? { text, files: [] } : { text: "", files };
}
