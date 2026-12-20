import { DEFAULT_GENERAL_SETTINGS } from "@codebot/ui/features/settings/app-settings";
import type { NotificationMatrixServer } from "@codebot/ui/features/settings/NotificationMatrix";
import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { createMemo } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import type { NotificationLevelsStore } from "./notification-levels-store";
import { SettingsNotificationsTab } from "./SettingsNotificationsTab";

const BLOCKED = "macOS blocks the notifications of CodeBot";

function Tab(props: {
  blocked: boolean;
  desktopNotifications: boolean;
  openSettings: () => void;
  refresh: () => void;
}) {
  const levels: NotificationLevelsStore = {
    matrixServers: createMemo<NotificationMatrixServer[]>(() => []),
    setAgentLevel: async () => undefined,
    retry: () => undefined,
  };
  return (
    <SettingsNotificationsTab
      value={{ ...DEFAULT_GENERAL_SETTINGS, desktopNotifications: props.desktopNotifications }}
      onUpdateSetting={() => undefined}
      onUpdateSettings={() => undefined}
      onTestNotification={() => undefined}
      onOpenNotificationSettings={props.openSettings}
      notificationsBlocked={props.blocked}
      onRefreshNotificationPermission={props.refresh}
      levels={levels}
      onSetServerLevel={async () => undefined}
      onSetServerMuted={async () => undefined}
    />
  );
}

function tab(blocked: boolean, desktopNotifications = true) {
  const openSettings = vi.fn();
  const refresh = vi.fn();
  render(() => (
    <Tab blocked={blocked} desktopNotifications={desktopNotifications} openSettings={openSettings} refresh={refresh} />
  ));
  return { openSettings, refresh };
}

describe("SettingsNotificationsTab", () => {
  it("says that macOS blocks the notifications and opens the system settings", async () => {
    const { openSettings, refresh } = tab(true);
    const row = (await screen.findByText(BLOCKED)).closest("[role='alert']");
    if (!(row instanceof HTMLElement)) throw new Error("The row is missing.");
    fireEvent.click(within(row).getByRole("button"));
    await waitFor(() => expect(openSettings).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(refresh).toHaveBeenCalled());
    fireEvent(window, new Event("focus"));
    await waitFor(() => expect(refresh.mock.calls.length).toBeGreaterThan(1));
  });

  it("shows no such row when macOS permits them or the switch is off", async () => {
    tab(false);
    await screen.findByText("Desktop notifications");
    expect(screen.queryByText(BLOCKED)).toBeNull();
    tab(true, false);
    expect(screen.queryByText(BLOCKED)).toBeNull();
  });
});
