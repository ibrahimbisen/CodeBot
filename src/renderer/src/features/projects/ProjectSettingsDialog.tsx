import {
  type AvatarColor,
  PROJECT_LIMITS,
  type ProjectAccessLevel,
  type ProjectAgent,
  type ProjectDetail,
  type ProjectRuntime,
  type ProjectSummary,
} from "@codebot/contracts/ipc";
import { PROJECT_SHARING_CAPABILITY } from "@codebot/contracts/team-protocol/project-sharing-v1";
import { PROJECT_PROVIDER_USE_CAPABILITY } from "@codebot/contracts/team-protocol/projects-v1";
import {
  Alert,
  AlertContent,
  AlertDescription,
  AlertIcon,
  Button,
  ConfirmDialog,
  Dialog,
  Field,
  FolderOpen,
  IconButton,
  Input,
  OctagonX,
  Pencil,
  Plus,
  Tabs,
  Textarea,
  Trash2,
  X,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createEffect, createMemo, createSignal, createStore, For, onSettled, Show, snapshot } from "solid-js";
import { useAgents } from "../agents/agents-context";
import { useServers } from "../servers/servers-context";
import { serverAdminPort } from "../servers/servers-port";
import { AccessLevelPicker, ProjectColorPicker, ProjectRoleInput } from "./ProjectFormParts";
import { ProjectModelPicker } from "./ProjectModelPicker";
import { ProjectProvidersSection } from "./ProjectProvidersSection";
import { ProjectSharingTab, SharingDialogs } from "./ProjectSharingTab";
import { runtimeOfProfile } from "./project-runtime";
import { createProjectSharing } from "./project-sharing-controller";
import { projectSlots } from "./project-slots";
import { useProjects } from "./projects-context";

const SECTIONS = ["general", "folders", "agents", "people", "providers", "danger"] as const;
type Section = (typeof SECTIONS)[number];

interface GeneralForm {
  name: string;
  color: AvatarColor | null;
  level: ProjectAccessLevel;
  runtime: ProjectRuntime | null;
  instructions: string;
  replyRule: string | null;
}

interface AgentForm {
  name: string;
  role: string;
  instructions: string;
  runtime: ProjectRuntime | null;
}

interface AgentEdit {
  agent: ProjectAgent | null;
  form: AgentForm;
}

interface SettingsDrafts {
  general: GeneralForm | null;
  agent: AgentEdit | null;
}

function generalFormOf(project: ProjectSummary | undefined): GeneralForm {
  return {
    name: project?.name ?? "",
    color: project?.color ?? null,
    level: project?.accessLevel ?? "normal",
    runtime: project?.defaultRuntime ?? null,
    instructions: project?.instructions ?? "",
    replyRule: project?.replyRule ?? null,
  };
}

function agentFormOf(agent: ProjectAgent | null): AgentForm {
  return {
    name: agent?.name ?? "",
    role: agent?.role ?? "",
    instructions: agent?.instructions ?? "",
    runtime: agent?.runtime ?? null,
  };
}

function sameForm(left: GeneralForm | AgentForm, right: GeneralForm | AgentForm): boolean {
  return JSON.stringify(left) === JSON.stringify(right);
}

export function ProjectSettingsDialog(props: { projectId: string; onClose: () => void }) {
  const { t, errorMessage } = useText();
  const projects = useProjects();
  const [section, setSection] = createSignal<Section>("general");
  const [drafts, setDrafts] = createStore<SettingsDrafts>({ general: null, agent: null });
  const [discarding, setDiscarding] = createSignal(false);
  const project = () => projects.project(props.projectId);
  const detail = () => projects.detailOf(props.projectId);
  const { activeServer, activeServerId, activeServerSupportsCapability, hostStatus } = useServers();
  const providerUseServed = () =>
    activeServer()?.kind !== "remote" || activeServerSupportsCapability(PROJECT_PROVIDER_USE_CAPABILITY);
  const myLevel = () => project()?.sharing?.myLevel;
  const isOwner = () => myLevel() === undefined || myLevel() === "owner";
  const peopleServed = () =>
    activeServerSupportsCapability(PROJECT_SHARING_CAPABILITY) &&
    myLevel() === "owner" &&
    (activeServer()?.kind === "remote" || hostStatus().configured);
  const online = () => (activeServer()?.state ?? "online") === "online";
  const sharing = createProjectSharing({
    projectId: props.projectId,
    port: projects.port,
    loadMembers: () => {
      const server = activeServer();
      return server ? serverAdminPort(server).listMembers() : window.codebot.servers.listMembers(activeServerId());
    },
    messageOf: (cause) => errorMessage(cause, t("project.settings.failed")),
    onSaved: () => {
      void projects.refreshProjects();
    },
    onDiscarded: () => props.onClose(),
  });
  let stopSharing: (() => void) | undefined;
  createEffect(peopleServed, (served) => {
    if (served && !stopSharing) stopSharing = sharing.start();
  });
  onSettled(() => () => stopSharing?.());

  function unsaved(): boolean {
    const { general, agent } = drafts;
    return (
      (general !== null && !sameForm(general, generalFormOf(project()))) ||
      (agent !== null && !sameForm(agent.form, agentFormOf(agent.agent)))
    );
  }

  function closeUnlessSharingAsks(): void {
    if (peopleServed() && sharing.dirty()) sharing.askDiscard();
    else props.onClose();
  }

  function requestClose(): void {
    if (unsaved()) setDiscarding(true);
    else closeUnlessSharingAsks();
  }

  createEffect(
    () => props.projectId,
    (id) => {
      void projects.loadDetail(id);
    },
  );

  return (
    <Dialog.Root
      open={true}
      onOpenChange={(open) => {
        if (!open) requestClose();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay>
          <Dialog.Content class="project-dialog project-settings-dialog" as="section">
            <header class="project-dialog-header">
              <Dialog.Title class="project-dialog-title">{t("project.settings.title")}</Dialog.Title>
              <Dialog.Description class="project-dialog-description">
                {t("project.settings.description", { name: project()?.name ?? "" })}
              </Dialog.Description>
            </header>
            <Show when={project()}>
              {(current) => (
                <Tabs.Root
                  value={section()}
                  onChange={(value) => {
                    const next = SECTIONS.find((entry) => entry === value);
                    if (next) setSection(next);
                  }}
                  class="project-settings-tabs"
                >
                  <Tabs.List aria-label={t("project.settings.sections")} class="project-settings-tab-list">
                    <Tabs.Trigger value="general">{t("project.settings.general")}</Tabs.Trigger>
                    <Show when={isOwner()}>
                      <Tabs.Trigger value="folders">{t("project.settings.folders")}</Tabs.Trigger>
                    </Show>
                    <Tabs.Trigger value="agents">{t("project.settings.agents")}</Tabs.Trigger>
                    <Show when={peopleServed()}>
                      <Tabs.Trigger value="people">{t("project.sharing.tab")}</Tabs.Trigger>
                    </Show>
                    <Show when={providerUseServed() && isOwner()}>
                      <Tabs.Trigger value="providers">{t("project.settings.providers")}</Tabs.Trigger>
                    </Show>
                    <Show when={isOwner()}>
                      <Tabs.Trigger value="danger">{t("project.settings.danger")}</Tabs.Trigger>
                    </Show>
                  </Tabs.List>
                  <Tabs.Content value="general" class="project-settings-panel">
                    <GeneralSection
                      projectId={current().id}
                      owner={isOwner()}
                      draft={drafts.general}
                      onDraft={(general) =>
                        setDrafts((state) => {
                          state.general = general;
                        })
                      }
                    />
                  </Tabs.Content>
                  <Show when={isOwner()}>
                    <Tabs.Content value="folders" class="project-settings-panel">
                      <FoldersSection projectId={current().id} detail={detail()} />
                    </Tabs.Content>
                  </Show>
                  <Tabs.Content value="agents" class="project-settings-panel">
                    <AgentsSection
                      projectId={current().id}
                      detail={detail()}
                      owner={isOwner()}
                      edit={drafts.agent}
                      onEdit={(agent) =>
                        setDrafts((state) => {
                          state.agent = agent;
                        })
                      }
                    />
                  </Tabs.Content>
                  <Show when={peopleServed()}>
                    <Tabs.Content value="people" class="project-settings-panel">
                      <ProjectSharingTab
                        project={current()}
                        controller={sharing}
                        online={online()}
                        agentNames={new Map((detail()?.agents ?? []).map((agent) => [agent.id, agent.name]))}
                        listShareChats={projects.port.listShareChats}
                        onOpenFolderLock={() => setSection("general")}
                      />
                    </Tabs.Content>
                  </Show>
                  <Show when={providerUseServed() && isOwner()}>
                    <Tabs.Content value="providers" class="project-settings-panel">
                      <ProjectProvidersSection projectId={current().id} detail={detail()} />
                    </Tabs.Content>
                  </Show>
                  <Show when={isOwner()}>
                    <Tabs.Content value="danger" class="project-settings-panel">
                      <DangerSection projectId={current().id} onArchived={requestClose} onClose={props.onClose} />
                    </Tabs.Content>
                  </Show>
                </Tabs.Root>
              )}
            </Show>
            <Show when={!(section() === "people" && peopleServed() && sharing.state.view.kind !== "list")}>
              <footer class="project-dialog-actions">
                <Button type="button" variant="secondary" onClick={requestClose}>
                  {t("common.close")}
                </Button>
              </footer>
            </Show>
            <Show when={peopleServed()}>
              <SharingDialogs controller={sharing} onOpenFolderLock={() => setSection("general")} />
            </Show>
            <ConfirmDialog
              open={discarding()}
              title={t("common.discardTitle")}
              description={t("common.discardDescription")}
              confirmLabel={t("common.discardConfirm")}
              onCancel={() => setDiscarding(false)}
              onConfirm={() => {
                setDiscarding(false);
                closeUnlessSharingAsks();
              }}
            />
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function ErrorLine(props: { message: string | null }) {
  return (
    <Show when={props.message}>
      {(message) => (
        <Alert tone="danger" role="alert">
          <AlertIcon>
            <OctagonX />
          </AlertIcon>
          <AlertContent>
            <AlertDescription>{message()}</AlertDescription>
          </AlertContent>
        </Alert>
      )}
    </Show>
  );
}

function GeneralSection(props: {
  projectId: string;
  owner: boolean;
  draft: GeneralForm | null;
  onDraft: (draft: GeneralForm | null) => void;
}) {
  const { t, errorMessage } = useText();
  const projects = useProjects();
  const current = () => projects.project(props.projectId);
  const form = createMemo(() => props.draft ?? generalFormOf(current()));
  const [busy, setBusy] = createSignal(false);
  const [saved, setSaved] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const agents = useAgents();
  const shownRuntime = (): ProjectRuntime =>
    form().runtime ??
    current()?.defaultRuntime ??
    runtimeOfProfile(agents.agentList().find((agent) => agent.id === current()?.agentIds[0]));

  function change(patch: Partial<GeneralForm>): void {
    props.onDraft({ ...snapshot(form()), ...patch });
    setSaved(false);
  }

  async function save(): Promise<void> {
    const sent = snapshot(form());
    if (busy() || !sent.name.trim()) return;
    setBusy(true);
    setError(null);
    setSaved(false);
    try {
      await projects.updateProject({
        projectId: props.projectId,
        name: sent.name.trim(),
        color: sent.color,
        ...(props.owner ? { accessLevel: sent.level } : {}),
        defaultRuntime: sent.runtime,
        instructions: sent.instructions,
        replyRule: sent.replyRule,
      });
      if (props.draft && sameForm(props.draft, sent)) props.onDraft(null);
      setSaved(true);
    } catch (cause) {
      setError(errorMessage(cause, t("project.settings.failed")));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form
      class="project-dialog-form"
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
    >
      <Field label={t("project.field.name")} htmlFor="project-settings-name">
        <Input
          id="project-settings-name"
          autocomplete="off"
          value={form().name}
          maxlength={PROJECT_LIMITS.name}
          onValueChange={(name) => change({ name })}
        />
      </Field>
      <Show when={props.owner}>
        <Field label={t("project.field.access")} description={t("project.field.accessNote")}>
          <AccessLevelPicker value={form().level} onChange={(level) => change({ level })} />
        </Field>
      </Show>
      <Field label={t("project.field.color")}>
        <ProjectColorPicker value={form().color} onChange={(color) => change({ color })} />
      </Field>
      <Field label={t("project.field.model")} description={t("project.field.modelHint")}>
        <ProjectModelPicker
          projectId={props.projectId}
          variant="field"
          runtime={shownRuntime()}
          label={t("project.field.model")}
          confirmName={form().name.trim() || t("project.field.model")}
          onChange={(runtime) => change({ runtime })}
        />
      </Field>
      <Field
        label={t("project.field.instructions")}
        htmlFor="project-settings-instructions"
        description={t("project.field.instructionsHint")}
      >
        <Textarea
          id="project-settings-instructions"
          rows={4}
          value={form().instructions}
          maxlength={PROJECT_LIMITS.instructions}
          onValueChange={(instructions) => change({ instructions })}
        />
      </Field>
      <Show when={projectSlots.settingsReplyRule}>
        {(slot) => {
          const entry = current();
          return entry
            ? slot()({
                project: entry,
                value: form().replyRule,
                disabled: busy(),
                onChange: (value) => change({ replyRule: value }),
              })
            : null;
        }}
      </Show>
      <ErrorLine message={error()} />
      <div class="project-settings-save">
        <Button type="submit" variant="default" loading={busy()} disabled={busy() || !form().name.trim()}>
          {t("project.settings.save")}
        </Button>
        <Show when={saved()}>
          <span class="project-settings-saved" role="status">
            {t("project.settings.saved")}
          </span>
        </Show>
      </div>
    </form>
  );
}

function FoldersSection(props: { projectId: string; detail: ProjectDetail | undefined }) {
  const { t, errorMessage } = useText();
  const projects = useProjects();
  const [error, setError] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(false);

  async function run(action: () => Promise<void>): Promise<void> {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (cause) {
      setError(errorMessage(cause, t("project.field.folderFailed")));
    } finally {
      setBusy(false);
    }
  }

  const changeMain = () =>
    run(async () => {
      const choice = await projects.chooseFolder(props.projectId);
      if (choice.outcome === "chosen")
        await projects.updateProject({ projectId: props.projectId, mainFolder: choice.path });
      else if (choice.outcome === "refused") setError(t("project.field.folderFailed"));
    });

  const addMore = () =>
    run(async () => {
      const choice = await projects.chooseFolder(props.projectId);
      if (choice.outcome === "chosen") {
        const change = await projects.addFolder(props.projectId, choice.path);
        if (change.outcome === "refused") setError(t("project.field.folderFailed"));
      } else if (choice.outcome === "refused") setError(t("project.field.folderFailed"));
    });

  return (
    <div class="project-dialog-form">
      <Field label={t("project.field.mainFolder")}>
        <div class="project-folder-field">
          <span class="project-folder-path" title={projects.project(props.projectId)?.mainFolder}>
            {projects.project(props.projectId)?.mainFolder}
          </span>
          <Button type="button" variant="secondary" disabled={busy()} onClick={() => void changeMain()}>
            <FolderOpen />
            {t("project.field.changeFolder")}
          </Button>
        </div>
      </Field>
      <Field label={t("project.field.folders")} description={t("project.field.foldersHint")}>
        <ul class="project-folder-list">
          <For each={props.detail?.folders.filter((folder) => !folder.main) ?? []}>
            {(folder) => (
              <li class="project-folder-item">
                <span class="project-folder-path" title={folder.path} data-missing={folder.found ? undefined : ""}>
                  {folder.path}
                </span>
                <IconButton
                  label={t("project.field.removeFolder", { folder: folder.path })}
                  size="icon-sm"
                  variant="ghost"
                  disabled={busy()}
                  onClick={() =>
                    void run(async () => {
                      await projects.removeFolder(props.projectId, folder.path);
                    })
                  }
                >
                  <X />
                </IconButton>
              </li>
            )}
          </For>
        </ul>
        <Button type="button" variant="secondary" disabled={busy()} onClick={() => void addMore()}>
          <Plus />
          {t("project.field.addFolder")}
        </Button>
      </Field>
      <ErrorLine message={error()} />
    </div>
  );
}

function AgentsSection(props: {
  projectId: string;
  detail: ProjectDetail | undefined;
  owner: boolean;
  edit: AgentEdit | null;
  onEdit: (edit: AgentEdit | null) => void;
}) {
  const { t, errorMessage } = useText();
  const projects = useProjects();
  const [removing, setRemoving] = createSignal<ProjectAgent | null>(null);
  const [error, setError] = createSignal<string | null>(null);
  const agents = () => props.detail?.agents ?? [];
  const open = (agent: ProjectAgent | null) => {
    const opened = agent && snapshot(agent);
    props.onEdit({ agent: opened, form: agentFormOf(opened) });
  };

  return (
    <div class="project-dialog-form">
      <Show
        when={props.edit}
        fallback={
          <>
            <ul class="project-agent-list">
              <For each={agents()}>
                {(agent) => (
                  <li class="project-agent-item">
                    <span class="project-agent-text">
                      <span class="project-agent-name">{agent.name}</span>
                      <span class="project-agent-role">{agent.role}</span>
                    </span>
                    <IconButton
                      label={t("project.agent.edit", { name: agent.name })}
                      size="icon-sm"
                      variant="ghost"
                      onClick={() => open(agent)}
                    >
                      <Pencil />
                    </IconButton>
                    <Show when={props.owner}>
                      <IconButton
                        label={t("project.agent.remove", { name: agent.name })}
                        size="icon-sm"
                        variant="ghost"
                        disabled={agents().length <= 1}
                        title={agents().length <= 1 ? t("project.agent.last") : undefined}
                        onClick={() => setRemoving(agent)}
                      >
                        <Trash2 />
                      </IconButton>
                    </Show>
                  </li>
                )}
              </For>
            </ul>
            <Show when={props.owner}>
              <div>
                <Button type="button" variant="secondary" onClick={() => open(null)}>
                  <Plus />
                  {t("project.agent.add")}
                </Button>
              </div>
            </Show>
          </>
        }
      >
        {(edit) => (
          <AgentFields
            projectId={props.projectId}
            agent={edit().agent}
            form={edit().form}
            onForm={(form) => props.onEdit({ agent: snapshot(edit().agent), form })}
            onDone={() => props.onEdit(null)}
          />
        )}
      </Show>
      <ErrorLine message={error()} />
      <ConfirmDialog
        open={removing() !== null}
        onCancel={() => setRemoving(null)}
        title={t("project.agent.removeTitle")}
        description={t("project.agent.removeDescription", { name: removing()?.name ?? "" })}
        confirmLabel={t("project.agent.removeConfirm")}
        onConfirm={async () => {
          const agent = removing();
          if (!agent) return;
          try {
            await projects.removeAgent(props.projectId, agent.id);
          } catch (cause) {
            setError(errorMessage(cause, t("project.agent.failed")));
          }
          setRemoving(null);
        }}
      />
    </div>
  );
}

function AgentFields(props: {
  projectId: string;
  agent: ProjectAgent | null;
  form: AgentForm;
  onForm: (form: AgentForm) => void;
  onDone: () => void;
}) {
  const { t, errorMessage } = useText();
  const projects = useProjects();
  const change = (patch: Partial<AgentForm>) => props.onForm({ ...snapshot(props.form), ...patch });
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const agents = useAgents();
  const shownRuntime = (): ProjectRuntime =>
    props.form.runtime ??
    projects.project(props.projectId)?.defaultRuntime ??
    runtimeOfProfile(
      agents
        .agentList()
        .find((agent) => agent.id === (props.agent?.id ?? projects.project(props.projectId)?.agentIds[0])),
    );

  async function save(): Promise<void> {
    const { name, role, instructions, runtime: chosen } = snapshot(props.form);
    if (busy() || !role.trim()) return;
    setBusy(true);
    setError(null);
    try {
      if (props.agent)
        await projects.updateAgent({
          projectId: props.projectId,
          agentId: props.agent.id,
          name,
          role,
          instructions,
          ...(chosen ? { runtime: chosen } : {}),
        });
      else
        await projects.createAgent(props.projectId, {
          name,
          role,
          instructions,
          runtime: chosen,
        });
      props.onDone();
    } catch (cause) {
      setError(errorMessage(cause, t("project.agent.failed")));
      setBusy(false);
    }
  }

  return (
    <form
      class="project-dialog-form"
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
    >
      <Field label={t("project.agent.role")} htmlFor="project-agent-role">
        <ProjectRoleInput
          id="project-agent-role"
          placeholder={t("project.agent.rolePlaceholder")}
          value={props.form.role}
          maxlength={PROJECT_LIMITS.agentRole}
          onChange={(role) => change({ role })}
        />
      </Field>
      <Field label={t("project.agent.name")} htmlFor="project-agent-name">
        <Input
          id="project-agent-name"
          autocomplete="off"
          value={props.form.name}
          maxlength={PROJECT_LIMITS.agentName}
          onValueChange={(name) => change({ name })}
        />
      </Field>
      <Field label={t("project.agent.model")}>
        <ProjectModelPicker
          projectId={props.projectId}
          variant="field"
          runtime={shownRuntime()}
          label={t("project.agent.model")}
          confirmName={props.form.name.trim() || t("agent.setup.nameFallback")}
          onChange={(runtime) => change({ runtime })}
        />
      </Field>
      <Field label={t("project.agent.instructions")} htmlFor="project-agent-instructions">
        <Textarea
          id="project-agent-instructions"
          rows={4}
          placeholder={t("project.agent.instructionsPlaceholder")}
          value={props.form.instructions}
          maxlength={PROJECT_LIMITS.agentInstructions}
          onValueChange={(instructions) => change({ instructions })}
        />
      </Field>
      <ErrorLine message={error()} />
      <div class="project-settings-save">
        <Button type="button" variant="ghost" disabled={busy()} onClick={props.onDone}>
          {t("common.cancel")}
        </Button>
        <Button type="submit" variant="default" loading={busy()} disabled={busy() || !props.form.role.trim()}>
          {t("project.agent.save")}
        </Button>
      </div>
    </form>
  );
}

function DangerSection(props: { projectId: string; onArchived: () => void; onClose: () => void }) {
  const { t } = useText();
  const projects = useProjects();
  const archived = () => projects.project(props.projectId)?.archivedAt !== null;
  return (
    <div class="project-dialog-form">
      <Field label={t("project.settings.archive")} description={t("project.settings.archiveHint")}>
        <div>
          <Button
            type="button"
            variant="secondary"
            onClick={() => {
              void (archived() ? projects.restoreProject(props.projectId) : projects.archiveProject(props.projectId));
              props.onArchived();
            }}
          >
            {t(archived() ? "project.settings.restore" : "project.settings.archive")}
          </Button>
        </div>
      </Field>
      <Field label={t("project.settings.delete")} description={t("project.settings.deleteHint")}>
        <div>
          <Button
            type="button"
            variant="destructive"
            onClick={() => {
              projects.setDeleteProjectId(props.projectId);
              props.onClose();
            }}
          >
            <Trash2 />
            {t("project.settings.delete")}
          </Button>
        </div>
      </Field>
    </div>
  );
}
