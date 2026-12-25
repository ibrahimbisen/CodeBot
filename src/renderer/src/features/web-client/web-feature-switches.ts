import {
  type AdvancedFeatureId,
  type AdvancedFeatureSettings,
  decodeAdvancedFeatureSettings,
} from "@codebot/contracts/ipc";
import {
  ADVANCED_FEATURES_CAPABILITY,
  ADVANCED_FEATURES_ROUTES,
} from "@codebot/contracts/team-protocol/advanced-features-v1";
import type { TeamApiRequest } from "@codebot/team-client/team-api-requests";
import { createMemo } from "solid-js";
import { hostReading } from "../advanced/host-switch";

interface KnownSwitches {
  serverId: string;
  settings: AdvancedFeatureSettings;
}

export function createWebFeatureSwitches(host: {
  serverId: () => string | undefined;
  online: () => boolean;
  capabilities: () => readonly string[];
  request: (serverId: string) => TeamApiRequest;
}) {
  const readable = createMemo(() =>
    host.online() && host.capabilities().includes(ADVANCED_FEATURES_CAPABILITY) ? host.serverId() : undefined,
  );
  const reading = hostReading<KnownSwitches>(readable, async (serverId) => ({
    serverId,
    settings: await host.request(serverId)(
      "POST",
      ADVANCED_FEATURES_ROUTES.settings,
      decodeAdvancedFeatureSettings,
      {},
    ),
  }));
  const known = createMemo<KnownSwitches | undefined>((previous) => {
    const serverId = host.serverId();
    return [reading.value(), previous].find((switches) => switches?.serverId === serverId);
  });
  return {
    enabled: (feature: AdvancedFeatureId): boolean => known()?.settings[feature] === true,
    pending: (): boolean => readable() !== undefined && known() === undefined && !reading.failed(),
  };
}
