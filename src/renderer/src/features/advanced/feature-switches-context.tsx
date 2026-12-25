import type { AdvancedFeatureId } from "@codebot/contracts/ipc";
import { createSimpleContext } from "../../simple-context";

interface FeatureSwitches {
  enabled: (feature: AdvancedFeatureId) => boolean;
}

const context = createSimpleContext({
  name: "FeatureSwitches",
  init: (props: { enabled: FeatureSwitches["enabled"] }): FeatureSwitches => ({
    enabled: (feature) => props.enabled(feature),
  }),
});

export const FeatureSwitchesProvider = context.provider;
export const useFeatureSwitches = context.use;
