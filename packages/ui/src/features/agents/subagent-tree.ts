import type { ConversationSubagent } from "@codebot/contracts/ipc";

export interface SubagentNode {
  subagent: ConversationSubagent;
  /** The depth under the main agent: 1 for a subagent of the main agent. */
  level: number;
  children: SubagentNode[];
}

/** The subagents as a tree by `parentId`, in the order of the list. A card without a known parent is a root. */
export function buildSubagentTree(subagents: readonly ConversationSubagent[]): SubagentNode[] {
  const byId = new Map(subagents.map((subagent) => [subagent.id, subagent]));
  const hasParent = (subagent: ConversationSubagent): boolean => {
    const seen = new Set([subagent.id]);
    let parentId = subagent.parentId;
    while (parentId !== undefined) {
      const parent = byId.get(parentId);
      if (!parent || seen.has(parentId)) return false;
      seen.add(parentId);
      parentId = parent.parentId;
    }
    return subagent.parentId !== undefined;
  };
  const childrenOf = new Map<string, ConversationSubagent[]>();
  const roots: ConversationSubagent[] = [];
  for (const subagent of subagents) {
    if (hasParent(subagent) && subagent.parentId !== undefined) {
      const siblings = childrenOf.get(subagent.parentId) ?? [];
      siblings.push(subagent);
      childrenOf.set(subagent.parentId, siblings);
    } else roots.push(subagent);
  }
  const node = (subagent: ConversationSubagent, level: number): SubagentNode => ({
    subagent,
    level,
    children: (childrenOf.get(subagent.id) ?? []).map((child) => node(child, level + 1)),
  });
  return roots.map((root) => node(root, 1));
}

export function descendantsOf(node: SubagentNode): ConversationSubagent[] {
  return node.children.flatMap((child) => [child.subagent, ...descendantsOf(child)]);
}

/** True when this card or a helper under it works. A branch like this starts open. */
export function branchRuns(node: SubagentNode): boolean {
  return node.subagent.status === "running" || node.children.some(branchRuns);
}

/** "claude-haiku-5-5" is "Haiku 5.5". A name in another shape stays as the provider gave it. */
export function subagentModelName(model: string | undefined): string | null {
  if (!model) return null;
  const match = /^claude-(opus|sonnet|haiku)-(\d+)(?:-(\d{1,2}))?(?:-\d{8})?(?:\[.*\])?$/u.exec(model);
  if (!match) return model;
  const [, family, major, minor] = match;
  const name = `${family?.charAt(0).toUpperCase()}${family?.slice(1)}`;
  return `${name} ${major}${minor ? `.${minor}` : ""}`;
}
