import type { MessageCatalog } from "../../message";
import { messages as chatInvitations } from "./chat-invitations";
import { messages as guestChat } from "./guest-chat";
import { messages as mobileAgent } from "./mobile/agent";
import { messages as mobileApp } from "./mobile/app";
import { messages as mobileAppLock } from "./mobile/appLock";
import { messages as mobileAuth } from "./mobile/auth";
import { messages as mobileBrowser } from "./mobile/browser";
import { messages as mobileChannel } from "./mobile/channel";
import { messages as mobileChat } from "./mobile/chat";
import { messages as mobileLink } from "./mobile/link";
import { messages as mobileLiveActivity } from "./mobile/liveActivity";
import { messages as mobileLivePages } from "./mobile/livePages";
import { messages as mobileMarketplace } from "./mobile/marketplace";
import { messages as mobileOnboarding } from "./mobile/onboarding";
import { messages as mobileRemoteTools } from "./mobile/remoteTools";
import { messages as mobileSearch } from "./mobile/search";
import { messages as mobileServer } from "./mobile/server";
import { messages as mobileSettings } from "./mobile/settings";
import { messages as mobileShare } from "./mobile/share";
import { messages as mobileShared } from "./mobile/shared";
import { messages as mobileVelm } from "./mobile/velm";
import { messages as mobileWorkflow } from "./mobile/workflow";
import { messages as mobileWorkspace } from "./mobile/workspace";
import { shared } from "./shared";
import { source } from "./source";

export const enMobile = {
  ...shared,
  ...source,
  ...chatInvitations,
  ...guestChat,
  ...mobileApp,
  ...mobileAppLock,
  ...mobileChat,
  ...mobileBrowser,
  ...mobileSearch,
  ...mobileAgent,
  ...mobileChannel,
  ...mobileAuth,
  ...mobileServer,
  ...mobileSettings,
  ...mobileLink,
  ...mobileLiveActivity,
  ...mobileLivePages,
  ...mobileVelm,
  ...mobileRemoteTools,
  ...mobileMarketplace,
  ...mobileOnboarding,
  ...mobileWorkspace,
  ...mobileWorkflow,
  ...mobileShare,
  ...mobileShared,
} as const satisfies MessageCatalog;

export type AppMobileMessages = typeof enMobile;
