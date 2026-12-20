export type NotificationSystemPermission = "granted" | "denied" | "not-determined";

export interface NotificationPreference {
  desktopNotifications: boolean;
  messagePreview: boolean;
  systemPermission?: NotificationSystemPermission;
}

export interface NotificationOpenedEvent {
  serverId: string;
  agentId: string;
  threadId: string | null;
  channelId?: string;
  directMemberId?: string;
}

export interface WorkflowNotificationOpenedEvent {
  serverId: string;
  workflowId: string;
}
