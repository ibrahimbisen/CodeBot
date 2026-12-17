import { lazy } from "solid-js";

export const AgentTemplateInstall = lazy(() =>
  import("./features/agent-templates/AgentTemplateInstall").then((module) => ({
    default: module.AgentTemplateInstall,
  })),
);
export const AgentUsagePanel = lazy(() =>
  import("./features/usage/AgentUsagePanel").then((module) => ({ default: module.AgentUsagePanel })),
);
export const AllAccountsSection = lazy(() =>
  import("./features/usage/AllAccountsSection").then((module) => ({ default: module.AllAccountsSection })),
);
export const LeftoverSection = lazy(() =>
  import("./features/leftover/LeftoverSection").then((module) => ({ default: module.LeftoverSection })),
);
export const LibraryPanel = lazy(() =>
  import("./features/files/LibraryPanel").then((module) => ({ default: module.LibraryPanel })),
);
export const CrmPage = lazy(() => import("./features/crm/CrmPage").then((module) => ({ default: module.CrmPage })));
export const LivePagesPage = lazy(() =>
  import("./features/live-pages/LivePagesPage").then((module) => ({ default: module.LivePagesPage })),
);
export const BrowsersPage = lazy(() =>
  import("./features/browser/BrowsersPage").then((module) => ({ default: module.BrowsersPage })),
);
export const ComputersPage = lazy(() =>
  import("./features/computers/ComputersPage").then((module) => ({ default: module.ComputersPage })),
);
export const VelmPage = lazy(() => import("./features/velm/VelmPage").then((module) => ({ default: module.VelmPage })));
export const CrmScreen = lazy(() =>
  import("./features/crm/CrmScreen").then((module) => ({ default: module.CrmScreen })),
);
export const ServerLibrary = lazy(() =>
  import("./features/files/ServerLibrary").then((module) => ({ default: module.ServerLibrary })),
);
export const DirectConversation = lazy(() =>
  import("@codebot/ui/features/conversation/DirectConversation").then((module) => ({
    default: module.DirectConversation,
  })),
);
export const GlobalSearch = lazy(() =>
  import("@codebot/ui/components/GlobalSearch").then((module) => ({ default: module.GlobalSearch })),
);
export const InitialSetup = lazy(() =>
  import("./features/onboarding/InitialSetup").then((module) => ({ default: module.InitialSetup })),
);
export const AddServerDialog = lazy(() =>
  import("@codebot/ui/features/servers/AddServerDialog").then((module) => ({ default: module.AddServerDialog })),
);
export const CreateLocalServerDialog = lazy(() =>
  import("@codebot/ui/features/servers/CreateLocalServerDialog").then((module) => ({
    default: module.CreateLocalServerDialog,
  })),
);
export const InstallServerDialog = lazy(() =>
  import("@codebot/ui/features/servers/InstallServerDialog").then((module) => ({
    default: module.InstallServerDialog,
  })),
);

export const JoinServerDialog = lazy(() =>
  import("@codebot/ui/features/servers/JoinServerDialog").then((module) => ({ default: module.JoinServerDialog })),
);
export const FirstRunFlow = lazy(() =>
  import("./features/onboarding/FirstRunFlow").then((module) => ({ default: module.FirstRunFlow })),
);
export const RemoteDesktopWorkspace = lazy(() =>
  import("@codebot/ui/features/remote-desktop/RemoteDesktopWorkspace").then((module) => ({
    default: module.RemoteDesktopWorkspace,
  })),
);
export const ServerSettingsModal = lazy(() =>
  import("./features/servers/ServerSettingsModal").then((module) => ({ default: module.ServerSettingsModal })),
);
export const SettingsModal = lazy(() =>
  import("./features/settings/SettingsModal").then((module) => ({ default: module.SettingsModal })),
);
export const MarketplaceModal = lazy(() =>
  import("./features/settings/MarketplaceModal").then((module) => ({ default: module.MarketplaceModal })),
);
export const WorkflowsPage = lazy(() =>
  import("./features/workflows/WorkflowsPage").then((module) => ({ default: module.WorkflowsPage })),
);
export const WorkflowsCanvas = lazy(() =>
  import("./features/workflows/WorkflowsCanvas").then((module) => ({ default: module.WorkflowsCanvas })),
);
export const ScheduleView = lazy(() =>
  import("./features/schedule/SchedulePanel").then((module) => ({ default: module.ScheduleView })),
);
export const TasksView = lazy(() =>
  import("./features/tasks/TasksView").then((module) => ({ default: module.TasksView })),
);
export const ServerOnboarding = lazy(() =>
  import("./features/onboarding/ServerOnboarding").then((module) => ({ default: module.ServerOnboarding })),
);
