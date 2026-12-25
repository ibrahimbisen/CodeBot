import { LOCAL_SERVER_ID, type RemovableRuntimes, type TeamMemberSummary } from "@codebot/contracts/ipc";
import { MachineResources } from "@codebot/ui/features/files/MachineResources";
import { StorageOverview } from "@codebot/ui/features/files/StorageOverview";
import { BackgroundProcessesSection } from "@codebot/ui/features/settings/BackgroundProcessesSection";
import type { SettingsCrumb } from "@codebot/ui/features/settings/SettingsDialogShell";
import { createEffect, createSignal, Show } from "solid-js";
import { type FilesPort, filesPort } from "./files-port";
import { createMachineResources } from "./machine-resources";
import { createServerBackgroundProcesses } from "./server-background-processes";
import { createServerAgents, createStorageUsage } from "./storage-usage";

export interface ServerStorageOptions {
  hostName: string;
  canManage: boolean;
  onOpenAgent: (agentId: string) => void;
  onShowMessage: (agentId: string, messageId: string) => void;
  members?: readonly TeamMemberSummary[];
  calls?: FilesPort;
  backgroundProcesses?: boolean;
}

export function ServerStoragePanel(
  props: ServerStorageOptions & {
    serverId: string;
    onDetailChange?: ((detail: SettingsCrumb | null) => void) | undefined;
  },
) {
  const calls = () => props.calls ?? filesPort();
  const storage = createStorageUsage(() => ({ serverId: props.serverId, input: { scope: "host" } }), calls);
  const machine = createMachineResources(() => ({ serverId: props.serverId, canManage: props.canManage }), calls);
  const agents = createServerAgents(() => props.serverId, calls);
  const processes = createServerBackgroundProcesses(
    () => ({
      serverId: props.serverId,
      shown: props.canManage && props.backgroundProcesses === true && calls().backgroundProcesses !== undefined,
    }),
    calls,
  );

  const runtimes = () => {
    const { getRemovableRuntimes, removeRemovableRuntimes } = calls().storage;
    return props.serverId === LOCAL_SERVER_ID && getRemovableRuntimes && removeRemovableRuntimes
      ? { getRemovableRuntimes, removeRemovableRuntimes }
      : undefined;
  };
  const noRuntimes: RemovableRuntimes = { bytes: 0, providers: [] };
  const [removableRuntimes, setRemovableRuntimes] = createSignal<RemovableRuntimes>(noRuntimes);
  createEffect(
    () => [storage.state.usage, runtimes()] as const,
    ([scan, port]) => {
      if (!scan || !port) return;
      let current = true;
      port
        .getRemovableRuntimes()
        .then((removable) => {
          if (current) setRemovableRuntimes(removable);
        })
        .catch(() => {
          if (current) setRemovableRuntimes(noRuntimes);
        });
      return () => {
        current = false;
      };
    },
  );

  async function removeRuntimes(): Promise<void> {
    const port = runtimes();
    if (!port) return;
    try {
      setRemovableRuntimes(await port.removeRemovableRuntimes());
    } finally {
      await storage.refresh(true);
    }
  }

  const freeBytes = () => storage.state.usage?.freeBytes ?? null;

  const usage = () => storage.state.usage;

  return (
    <StorageOverview
      hostName={props.hostName}
      state={storage.scanState()}
      error={storage.error()}
      scannedAt={usage()?.scannedAt ?? null}
      breakdown={usage()?.breakdown ?? []}
      freeBytes={freeBytes()}
      agents={agents() ?? []}
      agentUsage={usage()?.agents ?? []}
      conversations={usage()?.conversations ?? []}
      files={usage()?.files ?? []}
      canManage={props.canManage}
      onRescan={() => void storage.refresh(true)}
      onDetailChange={props.onDetailChange}
      onOpenAgent={props.onOpenAgent}
      onOpenConversation={(conversationId) => {
        const agentId = usage()?.conversations.find((chat) => chat.id === conversationId)?.agentId;
        if (agentId) props.onOpenAgent(agentId);
      }}
      onClear={storage.clear}
      runtimeBytes={runtimes() ? removableRuntimes().bytes : 0}
      runtimeProviders={removableRuntimes().providers}
      onRemoveRuntimes={removeRuntimes}
      onPreviewFile={(file) => void storage.fileAction(file, "open", { onShowInChat: () => undefined })}
      machine={
        <>
          <Show when={machine.state.available}>
            <MachineResources
              metrics={machine.state.metrics}
              error={machine.state.error}
              alerts={machine.state.alerts}
              members={props.members ?? []}
              onChangeAlerts={machine.saveAlerts}
            />
          </Show>
          <Show when={processes.state.processes}>
            {(list) => (
              <BackgroundProcessesSection
                processes={list()}
                loadFailed={processes.state.loadFailed}
                agents={processes.state.agents}
                stopping={processes.state.stopping}
                onStop={processes.stop}
              />
            )}
          </Show>
        </>
      }
      onFileAction={(file, action) =>
        storage.fileAction(file, action, {
          onShowInChat: (row) => {
            if (row.agentId && row.messageId) props.onShowMessage(row.agentId, row.messageId);
          },
        })
      }
    />
  );
}
