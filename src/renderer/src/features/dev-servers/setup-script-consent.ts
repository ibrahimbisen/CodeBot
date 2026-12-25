import { isDynamicRecord, isString } from "@codebot/contracts/runtime-values";

const STORAGE_KEY = "codebot:project-setup-scripts:v1";

export type SetupAnswer = "run" | "skip";

interface StoredAnswer {
  command: string;
  answer: SetupAnswer;
}

function storedAnswer(value: unknown): StoredAnswer | null {
  if (!isDynamicRecord(value) || !isString(value.command)) return null;
  return value.answer === "run" || value.answer === "skip" ? { command: value.command, answer: value.answer } : null;
}

function answersIn(stored: unknown): Record<string, StoredAnswer> {
  if (!isDynamicRecord(stored)) return {};
  return Object.fromEntries(
    Object.entries(stored).flatMap(([scope, value]) => {
      const answer = storedAnswer(value);
      return answer ? [[scope, answer]] : [];
    }),
  );
}

function storedAnswers(): Record<string, StoredAnswer> {
  try {
    return answersIn(JSON.parse(window.localStorage.getItem(STORAGE_KEY) ?? "{}"));
  } catch {
    return {};
  }
}

/** What the user of this computer said about this setup command of a project. The project folder cannot answer. */
export function setupAnswer(scope: string, command: string): SetupAnswer | null {
  const stored = storedAnswers()[scope];
  return stored?.command === command ? stored.answer : null;
}

export function rememberSetupAnswer(scope: string, command: string, answer: SetupAnswer): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify({ ...storedAnswers(), [scope]: { command, answer } }));
  } catch {}
}
