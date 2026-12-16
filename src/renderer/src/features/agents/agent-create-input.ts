import type { CreateAgentInput } from "@codebot/contracts/ipc";
import { retryOperationIds } from "@codebot/team-client/retry-operation-id";
import { createAgentInitialMessage } from "@codebot/ui/features/agents/agent-initial-message";
import type { FirstAgentDraft } from "@codebot/ui/features/agents/FirstAgentSetup";

export type NewAgentDraft = Pick<FirstAgentDraft, "name" | "purpose" | "avatarSeed" | "avatarHue" | "avatarColor"> &
  Partial<Pick<FirstAgentDraft, "provider" | "model" | "reasoningEffort" | "providerAccountId">>;

export function newAgentInput(
  draft: NewAgentDraft,
  createModelSupported: boolean,
  welcomeSupported: boolean,
  welcomeLanguage: string,
): CreateAgentInput {
  return {
    name: draft.name.trim(),
    description: draft.purpose.trim() || "General-purpose assistant",
    avatarSeed: draft.avatarSeed,
    avatarHue: draft.avatarHue,
    avatarColor: draft.avatarColor ?? null,
    ...(createModelSupported && draft.provider && draft.model
      ? {
          provider: draft.provider,
          model: draft.model,
          ...(draft.reasoningEffort ? { reasoningEffort: draft.reasoningEffort } : {}),
          ...(draft.providerAccountId ? { providerAccountId: draft.providerAccountId } : {}),
        }
      : {}),
    initialMessage: createAgentInitialMessage(draft, welcomeSupported, welcomeLanguage),
  };
}

const createOperationIds = retryOperationIds(() => crypto.randomUUID());

/**
 * Creates the agent on a computer. A computer other than this one gets an operation ID. After a failed create, a retry
 * of the same request reuses the ID, so the computer returns the first agent and does not make a second one.
 */
export async function createWithOperationId<T>(
  create: (input: CreateAgentInput) => Promise<T>,
  input: CreateAgentInput,
  serverId: string,
  remote: boolean,
): Promise<T> {
  if (!remote) return create(input);
  const operation = createOperationIds([serverId, input]);
  try {
    return await create({ ...input, operationId: operation.id });
  } catch (error) {
    operation.failed();
    throw error;
  }
}
