import { ATTACHMENT_LIMITS, INPUT_LIMITS } from "@codebot/contracts/input-limits";
import { sourceText } from "@codebot/i18n/source";

export interface NamedFile {
  file: File;
  name: string;
}

export function importRefusal(files: readonly NamedFile[]): string | null {
  if (files.length > INPUT_LIMITS.attachments)
    return sourceText("error.attachment.tooMany", { limit: INPUT_LIMITS.attachments });
  const large = files.find(({ file }) => file.size > ATTACHMENT_LIMITS.fileBytes);
  if (large) return sourceText("error.attachment.namedFileTooLarge", { name: large.name });
  const total = files.reduce((sum, { file }) => sum + file.size, 0);
  return total > ATTACHMENT_LIMITS.totalBytes ? sourceText("error.attachment.totalTooLarge") : null;
}
