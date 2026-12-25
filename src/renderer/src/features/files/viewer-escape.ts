import { escapeBelongsToLayer } from "@codebot/ui";

export function escapeClosesViewer(event: KeyboardEvent): boolean {
  return event.key === "Escape" && !event.defaultPrevented && !escapeBelongsToLayer(event);
}
