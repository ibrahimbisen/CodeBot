import {
  type AdvancedFeatureSettings,
  DEFAULT_ADVANCED_FEATURES,
  DEFAULT_HOST_BROWSER_SWITCH,
  DEFAULT_HOST_BROWSER_TAB_LIMIT,
  type HostAdminDesktopApi,
} from "@codebot/contracts/ipc";

export function createMockAdvancedFeatures(
  initial: Partial<AdvancedFeatureSettings> = {},
): Pick<
  HostAdminDesktopApi,
  | "getAdvancedFeatures"
  | "setAdvancedFeature"
  | "getBrowserSwitch"
  | "setBrowserSwitch"
  | "getBrowserTabLimit"
  | "setBrowserTabLimit"
> {
  let browser = { ...DEFAULT_HOST_BROWSER_SWITCH };
  let tabLimit = { ...DEFAULT_HOST_BROWSER_TAB_LIMIT };
  let settings: AdvancedFeatureSettings = { ...DEFAULT_ADVANCED_FEATURES, ...initial };
  return {
    getBrowserSwitch: async () => ({ ...browser }),
    setBrowserSwitch: async (enabled) => {
      browser = { enabled };
      return { ...browser };
    },
    getBrowserTabLimit: async () => ({ ...tabLimit }),
    setBrowserTabLimit: async (limit) => {
      tabLimit = { limit };
      return { ...tabLimit };
    },
    getAdvancedFeatures: async () => ({ ...settings }),
    setAdvancedFeature: async ({ feature, enabled }) => {
      settings = { ...settings, [feature]: enabled };
      return { ...settings };
    },
  };
}
