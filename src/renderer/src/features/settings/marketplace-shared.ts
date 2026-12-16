import type { MarketplaceAgentSummary, MarketplaceSkillSummary } from "@codebot/contracts/ipc";
import { MarketplaceHomeCache } from "@codebot/ui/features/marketplace/marketplace-listing";
import { currentText } from "@codebot/ui/text";
import { skillUpdateChanges } from "../../skill-update-changes";
import type { MarketplaceCalls } from "./marketplace-calls";

const skillHomeCaches = new WeakMap<
  MarketplaceCalls["skills"]["list"],
  MarketplaceHomeCache<MarketplaceSkillSummary>
>();
const agentHomeCaches = new WeakMap<
  MarketplaceCalls["agents"]["list"],
  MarketplaceHomeCache<MarketplaceAgentSummary>
>();

function homeCacheFor<K extends WeakKey, C>(caches: WeakMap<K, C>, key: K, create: () => C): C {
  const cached = caches.get(key);
  if (cached) return cached;
  const created = create();
  caches.set(key, created);
  return created;
}

export const skillHomeCache = (calls: MarketplaceCalls) =>
  homeCacheFor(skillHomeCaches, calls.skills.list, () => new MarketplaceHomeCache<MarketplaceSkillSummary>());
export const agentHomeCache = (calls: MarketplaceCalls) =>
  homeCacheFor(agentHomeCaches, calls.agents.list, () => new MarketplaceHomeCache<MarketplaceAgentSummary>());

export function marketplaceErrorMessage(cause: unknown): string {
  const text = currentText();
  // The skill installer's "UPDATE_CHANGED:{json}" is a confirm request, never a text for the user.
  if (skillUpdateChanges(cause)) return text.t("marketplace.error.skillChanged");
  return text.errorMessage(cause, text.t("marketplace.error.actionFailed"));
}
