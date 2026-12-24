export type FileSaver = (blob: Blob, name: string) => Promise<string | null>;

const LINK_LIFE_MS = 60_000;

async function saveWithLink(blob: Blob, name: string): Promise<string> {
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), LINK_LIFE_MS);
  return name;
}

let saver: FileSaver = saveWithLink;

export function setFileSaver(next: FileSaver): void {
  saver = next;
}

export function saveFile(blob: Blob, name: string): Promise<string | null> {
  return saver(blob, name);
}
