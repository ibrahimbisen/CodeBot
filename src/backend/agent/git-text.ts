import { type DraftGitTextInput, GIT_TEXT_LIMITS, type GitTextDraft } from "@codebot/contracts/ipc";
import type { DynamicRecord } from "@codebot/contracts/runtime-values";

export function gitTextPrompt(input: DraftGitTextInput): string {
  const fields = [
    '"message": a git commit message. First line: an imperative summary of at most 72 characters. Then, if useful, one empty line and a short body that says why.',
  ];
  if (input.branch)
    fields.push(
      '"branch": a short new git branch name in kebab-case, with a type prefix such as feat/, fix/ or chore/. Only a-z, 0-9, - and /.',
    );
  if (input.pullRequest) {
    fields.push('"title": a pull request title of at most 72 characters.');
    fields.push('"body": a pull request description in Markdown: a short summary and a list of the main changes.');
  }
  return [
    "You write git texts for the changes below. Describe only what the diff shows. Do not invent facts.",
    `Answer with one JSON object and nothing else. Its fields:\n- ${fields.join("\n- ")}`,
    "",
    `Current branch: ${input.currentBranch ?? "(detached)"}`,
    "",
    `Changes (git status, then the diff):\n${input.diff}`,
    "",
  ].join("\n");
}

function field(record: DynamicRecord, key: string, limit: number): string | null {
  const value = record[key];
  if (typeof value !== "string" || value.trim() === "") return null;
  return value.trim().slice(0, limit);
}

export function gitBranchName(text: string): string | null {
  let name = "";
  for (const character of text.trim().toLowerCase()) {
    if (/[a-z0-9/]/u.test(character)) name += character;
    else if (name !== "" && !name.endsWith("-")) name += "-";
  }
  const trimmed = name
    .replace(/^[-/]+|[-/]+$/gu, "")
    .slice(0, 60)
    .replace(/^[-/]+|[-/]+$/gu, "");
  return trimmed === "" ? null : trimmed;
}

export function decodeGitText(answer: DynamicRecord, input: DraftGitTextInput): GitTextDraft | null {
  const message = field(answer, "message", GIT_TEXT_LIMITS.message);
  if (message === null) return null;
  const branch = input.branch ? field(answer, "branch", GIT_TEXT_LIMITS.branch) : null;
  return {
    message,
    branch: branch === null ? null : gitBranchName(branch),
    title: input.pullRequest ? field(answer, "title", GIT_TEXT_LIMITS.title) : null,
    body: input.pullRequest ? field(answer, "body", GIT_TEXT_LIMITS.body) : null,
  };
}
