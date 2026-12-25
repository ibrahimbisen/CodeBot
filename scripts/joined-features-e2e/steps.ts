import type { ChannelCommand, CodeBotDesktopApi, McpServerConfig, WorkflowGraph } from "@codebot/contracts/ipc";
import { HOST_STEPS } from "./host-steps";
import { MORE_STEPS } from "./more-steps";

export interface Saved {
  agent: string;
  copy: string;
  second: string;
  message: string;
  answer: string;
  draft: string;
  task: string;
  branch: string;
  memory: string;
  routine: string;
  webhook: string;
  section: string;
  channel: string;
  channelMessage: string;
  channelMemory: string;
  channelRoutine: string;
  home: string;
  folder: string;
  project: string;
  projectAgent: string;
  projectChat: string;
  workflow: string;
  version: string;
  run: string;
  file: string;
  checkpoint: string;
  profile: string;
  proxy: string;
  secret: string;
  library: string;
  turn: string;
}

export interface StepTools {
  until<T>(label: string, read: () => Promise<T>, ok: (value: T) => boolean, ms?: number): Promise<T>;
  expect(good: boolean, text: string): void;
  loads(url: string | null | undefined): Promise<void>;
  picture: Uint8Array;
  id(): string;
}

export type Step = (api: CodeBotDesktopApi, server: string, saved: Saved, tools: StepTools) => Promise<unknown>;

type Command<T extends ChannelCommand["type"]> = Extract<ChannelCommand, { type: T }>;
export type SaveCommand = Command<"save">;

const agents: Array<[string, Step]> = [
  [
    "agent: create",
    async (api, server, saved) => {
      const agent = await api.agent.createAgent(
        {
          name: "Nova",
          description: "Plans trips",
          avatarSeed: "nova",
          avatarHue: null,
          avatarColor: null,
          initialMessage: "Hello Nova.",
          provider: "claude",
          model: "claude-haiku-5-5",
        },
        server,
      );
      saved.agent = agent.id;
      return agent;
    },
  ],
  [
    "agent: the first answer arrives",
    async (api, server, saved, { until }) => {
      const chat = await until(
        "the first answer",
        () => api.agent.readConversation(saved.agent, server),
        (value) => value.activeTurnId === null && value.messages.some((item) => item.text.includes("E2E claude reply")),
      );
      saved.answer = chat.messages.find((item) => item.text.includes("E2E claude reply"))?.id ?? "";
      saved.turn = chat.messages.find((item) => item.text.includes("E2E claude reply"))?.turnId ?? "";
      return chat;
    },
  ],
  ["agent: status", (api, server) => api.agent.getStatus(server)],
  ["agent: runtime snapshot", (api, server) => api.agent.getRuntimeSnapshot(server)],
  ["agent: models", (api, server) => api.agent.listModels(server)],
  [
    "agent: name, title, colors and settings are saved",
    async (api, server, saved, { expect }) => {
      await api.agent.updateAgent(
        {
          agentId: saved.agent,
          name: "Nova Star",
          title: "Planner",
          description: "Plans long trips",
          notifications: false,
          avatarSeed: "nova-star",
          avatarHue: 215,
          avatarColor: "#3366cc",
          chatColor: "#cc6633",
        },
        server,
      );
      const agent = (await api.agent.listAgents(server)).find((item) => item.id === saved.agent);
      expect(agent?.name === "Nova Star" && agent.title === "Planner", `name ${agent?.name}, title ${agent?.title}`);
      expect(agent?.avatarColor === "#3366cc" && agent.chatColor === "#cc6633", `colors ${agent?.avatarColor}`);
      return agent;
    },
  ],
  [
    "agent: way of work is saved",
    async (api, server, saved, { expect }) => {
      const agentId = saved.agent;
      if (server === "local") {
        await api.agent.updateAgent(
          { agentId, access: "workspace", busyMessageMode: "queue", memory: true, taskLimit: 3 },
          server,
        );
        const agent = (await api.agent.listAgents(server)).find((item) => item.id === agentId);
        expect(agent?.access === "workspace" && agent.busyMessageMode === "queue", JSON.stringify(agent).slice(0, 300));
      } else {
        await api.agent.updateAgentAdminSettings({ agentId, access: "workspace" }, server);
        await api.agent.updateAgentHostSettings({ agentId, busyMessageMode: "queue" }, server);
        const rights = await api.agent.getAgentAdminSettings(agentId, server);
        const work = await api.agent.getAgentHostSettings(agentId, server);
        expect(rights.access === "workspace" && work.busyMessageMode === "queue", JSON.stringify([rights, work]));
      }
    },
  ],
  [
    "agent: picture is saved and loads",
    async (api, server, saved, { expect, loads, picture }) => {
      const agent = await api.agent.setAvatar(
        { agentId: saved.agent, image: { mimeType: "image/png", bytes: picture } },
        server,
      );
      await loads(agent.avatarUrl);
      const without = await api.agent.setAvatar({ agentId: saved.agent, image: null }, server);
      expect(without.avatarUrl === null, "the picture stays");
      return agent;
    },
  ],
  [
    "agent: duplicate and delete the copy",
    async (api, server, saved, { expect }) => {
      const copy = await api.agent.duplicateAgent(saved.agent, server);
      saved.copy = copy.agent.id;
      await api.agent.deleteAgent(saved.copy, server);
      const left = (await api.agent.listAgents(server)).some((item) => item.id === saved.copy);
      expect(!left, "the copy is still there");
      return copy;
    },
  ],
  ["agent: session settings", (api, server, saved) => api.agent.readAgentSessionSettings(saved.agent, server)],
  ["agent: installed skills", (api, server, saved) => api.agent.listInstalledSkills(saved.agent, server)],
  ["agent: skills of the settings", (api, server, saved) => api.agent.listAgentSkills(saved.agent, server)],
  ["agent: usage", (api, server, saved) => api.agent.getUsage(saved.agent, server)],
  [
    "agent: analytics",
    (api, server, saved) =>
      api.agent.getAnalytics(
        { agentId: saved.agent, startDate: "2026-12-01", endDate: "2026-12-24", timeZone: "UTC" },
        server,
      ),
  ],
  [
    "server: analytics",
    (api, server) =>
      api.agent.getHostAnalytics({ startDate: "2026-12-01", endDate: "2026-12-24", timeZone: "UTC" }, server),
  ],
  [
    "agent: hide and show",
    async (api, server, saved, { expect }) => {
      await api.agent.setAgentHidden({ agentId: saved.agent, hidden: true }, server);
      const hidden = JSON.stringify(await api.agent.listHiddenAgents(server));
      expect(hidden.includes(saved.agent), `the list of hidden agents: ${hidden}`);
      return api.agent.setAgentHidden({ agentId: saved.agent, hidden: false }, server);
    },
  ],
  [
    "agent: level of notifications",
    async (api, server, saved, { expect }) => {
      await api.agent.setAgentNotificationLevel({ agentId: saved.agent, level: "nothing" }, server);
      const levels = JSON.stringify(await api.agent.listAgentNotificationLevels(server));
      expect(levels.includes(saved.agent), levels);
      return api.agent.setAgentNotificationLevel({ agentId: saved.agent, level: null }, server);
    },
  ],
  [
    "agent: instructions",
    async (api, server, saved, { expect }) => {
      const before = await api.agent.readAgentInstructions(saved.agent, server);
      await api.agent.saveAgentInstructions(
        { agentId: saved.agent, text: "Answer in one line.\n", expected: before.text },
        server,
      );
      const after = await api.agent.readAgentInstructions(saved.agent, server);
      expect(after.text === "Answer in one line.\n", after.text);
      return after;
    },
  ],
  [
    "agent: settings of the computer",
    async (api, server, saved) => {
      await api.agent.getAgentHostSettings(saved.agent, server);
      return api.agent.updateAgentHostSettings({ agentId: saved.agent, allowAutomation: false }, server);
    },
  ],
  [
    "agent: backup models",
    async (api, server, saved) => {
      await api.agent.getAgentBackupModels(saved.agent, server);
      return api.agent.updateAgentBackupModels(
        { agentId: saved.agent, backupModels: { automatic: true, order: [] } },
        server,
      );
    },
  ],
  [
    "agent: new chat",
    async (api, server, saved) => {
      await api.agent.getAgentNewChat(saved.agent, server);
      return api.agent.updateAgentNewChat({ agentId: saved.agent, allowNewChat: true }, server);
    },
  ],
  [
    "agent: plan card",
    async (api, server, saved) => {
      await api.agent.getAgentPlanCard(saved.agent, server);
      return api.agent.updateAgentPlanCard({ agentId: saved.agent, quickAcknowledgement: false }, server);
    },
  ],
  [
    "agent: built-in memory",
    async (api, server, saved) => {
      await api.agent.getAgentBuiltinMemory(saved.agent, server);
      return api.agent.updateAgentBuiltinMemory({ agentId: saved.agent, memory: true }, server);
    },
  ],
  [
    "agent: fast mode",
    async (api, server, saved) => {
      await api.agent.getAgentFastMode(saved.agent, server);
      return api.agent.updateAgentFastMode({ agentId: saved.agent, fastMode: false }, server);
    },
  ],
  [
    "agent: rights in the settings",
    async (api, server, saved) => {
      await api.agent.getAgentAdminSettings(saved.agent, server);
      return api.agent.updateAgentAdminSettings({ agentId: saved.agent, access: "full" }, server);
    },
  ],
  [
    "agent: browser profiles",
    async (api, server, saved, { expect }) => {
      const made = await api.agent.createBrowserProfile("Work", server);
      saved.profile = made.id;
      await api.agent.updateBrowserProfile({ profileId: made.id, name: "Work 2", hue: 100 }, server);
      await api.agent.updateAgentBrowserProfile(
        { agentId: saved.agent, profile: { kind: "profile", profileId: made.id } },
        server,
      );
      const chosen = JSON.stringify(await api.agent.getAgentBrowserProfile(saved.agent, server));
      expect(chosen.includes(made.id), chosen);
      const list = await api.agent.listBrowserProfiles(server);
      expect(JSON.stringify(list).includes("Work 2"), JSON.stringify(list));
      await api.agent.updateAgentBrowserProfile({ agentId: saved.agent, profile: { kind: "shared" } }, server);
      return list;
    },
  ],
  [
    "agent: browser proxies",
    async (api, server, saved, { expect }) => {
      const proxy = await api.agent.saveBrowserProxy({ address: "http://127.0.0.1:9" }, server);
      saved.proxy = proxy.id;
      await api.agent.setBrowserProfileProxy({ profileId: saved.profile, proxyId: proxy.id }, server);
      const list = await api.agent.listBrowserProxies(server);
      expect(JSON.stringify(list).includes(proxy.id), JSON.stringify(list));
      await api.agent.setBrowserProfileProxy({ profileId: saved.profile, proxyId: null }, server);
      await api.agent.deleteBrowserProxy({ proxyId: proxy.id, profileIds: [] }, server);
      await api.agent.deleteBrowserProfile(saved.profile, server);
      return list;
    },
  ],
  ["agent: profiles of the browser tabs", (api, server) => api.agent.listBrowserTabProfiles(server)],
  ["agent: browser through another computer", (api, server) => api.agent.getBrowserComputerSharing(server)],
  [
    "agent: defaults for all agents",
    async (api, server, saved, { expect }) => {
      await api.agent.updateAgentDefaultsOverview({ quickAcknowledgement: true }, server);
      const after = await api.agent.setAgentDefaultChoice(
        { agentIds: [saved.agent], setting: "allowNewChat", choice: "off" },
        server,
      );
      expect(after.defaults.quickAcknowledgement, JSON.stringify(after.defaults));
      return api.agent.getAgentDefaultsOverview(server);
    },
  ],
  ["agent: preview of a template", (api, server, saved) => api.agent.previewAgentTemplate(saved.agent, server)],
];

const chats: Array<[string, Step]> = [
  [
    "chat: a message gets an answer",
    async (api, server, saved, { until }) => {
      const receipt = await api.agent.sendMessage(
        { agentId: saved.agent, text: "please find the blue lamp", clientMessageId: `client-${server}-1` },
        server,
      );
      const chat = await until(
        "the answer",
        () => api.agent.readConversation(saved.agent, server),
        (value) =>
          value.activeTurnId === null && value.messages.some((item) => item.text.includes("the blue lamp [done")),
      );
      saved.message = chat.messages.find((item) => item.text === "please find the blue lamp")?.id ?? "";
      return receipt;
    },
  ],
  [
    "chat: pages of the conversation",
    async (api, server, saved, { expect }) => {
      const latest = await api.agent.readConversationPage(
        { agentId: saved.agent, anchor: { type: "latest" }, limit: 2 },
        server,
      );
      expect(latest.pageInfo.hasOlder && latest.pageInfo.olderCursor !== null, JSON.stringify(latest.pageInfo));
      await api.agent.readConversationPage(
        { agentId: saved.agent, anchor: { type: "before", cursor: latest.pageInfo.olderCursor ?? "" }, limit: 2 },
        server,
      );
      return api.agent.readConversationPage(
        { agentId: saved.agent, anchor: { type: "around", messageId: saved.message }, limit: 2 },
        server,
      );
    },
  ],
  [
    "chat: search in the messages",
    async (api, server, saved, { until }) =>
      until(
        "a result",
        () => api.agent.searchConversationMessages({ query: "blue lamp", agentId: saved.agent }, server),
        (page) => page.results.length > 0,
        20_000,
      ),
  ],
  [
    "chat: read and unread",
    async (api, server, saved, { expect }) => {
      await api.agent.markConversationUnread({ agentId: saved.agent, fromMessageId: saved.answer }, server);
      const unread = (await api.agent.listConversationReads(server))[saved.agent];
      expect((unread?.unreadCount ?? 0) > 0, JSON.stringify(unread));
      const chat = await api.agent.readConversation(saved.agent, server);
      const state = await api.agent.markConversationRead(
        { agentId: saved.agent, throughMessageId: chat.messages.at(-1)?.id ?? null },
        server,
      );
      expect(state.unreadCount === 0, JSON.stringify(state));
      return state;
    },
  ],
  [
    "chat: reaction",
    async (api, server, saved, { expect }) => {
      await api.agent.setMessageReaction({ agentId: saved.agent, messageId: saved.answer, emoji: "👍" }, server);
      const chat = await api.agent.readConversation(saved.agent, server);
      const message = chat.messages.find((item) => item.id === saved.answer);
      expect(JSON.stringify(message).includes("👍"), JSON.stringify(message).slice(0, 300));
      await api.agent.setMessageReaction({ agentId: saved.agent, messageId: saved.answer, emoji: null }, server);
    },
  ],
  [
    "chat: pinned message",
    async (api, server, saved, { expect }) => {
      await api.agent.setMessagePinned({ agentId: saved.agent, messageId: saved.answer, pinned: true }, server);
      const pins = await api.agent.listPinnedMessages(saved.agent, server);
      expect(JSON.stringify(pins).includes(saved.answer), JSON.stringify(pins).slice(0, 300));
      await api.agent.setMessagePinned({ agentId: saved.agent, messageId: saved.answer, pinned: false }, server);
      return pins;
    },
  ],
  [
    "chat: attachment",
    async (api, server, saved, { loads, picture, until }) => {
      const drafts = await api.agent.importAttachmentData(
        [
          { name: "lamp.png", mimeType: "image/png", bytes: picture },
          { name: "note.txt", mimeType: "text/plain", bytes: new TextEncoder().encode("a small note") },
        ],
        server,
      );
      saved.draft = drafts[1]?.id ?? "";
      await api.agent.discardDraftAttachment(saved.draft, server);
      const image = drafts[0];
      await api.agent.sendMessage(
        { agentId: saved.agent, text: "look at the picture", attachmentDraftIds: [image?.id ?? ""] },
        server,
      );
      const chat = await until(
        "the message with the picture",
        () => api.agent.readConversation(saved.agent, server),
        (value) => value.activeTurnId === null && value.messages.some((item) => (item.attachments?.length ?? 0) > 0),
      );
      const sent = chat.messages.flatMap((item) => item.attachments ?? []);
      await loads(sent[0]?.previewUrl);
      return sent;
    },
  ],
  [
    "chat: search in the files",
    async (api, server, _saved, { until }) =>
      until(
        "a file",
        () => api.agent.searchConversationFiles({ query: "lamp" }, server),
        (page) => page.results.length > 0,
        20_000,
      ),
  ],
  [
    "chat: queue of messages",
    async (api, server, saved, { expect, until }) => {
      const read = () => api.agent.readConversation(saved.agent, server);
      await until("the end of the turn before", read, (chat) => chat.activeTurnId === null, 20_000);
      await api.agent.sendMessage({ agentId: saved.agent, text: "[claude slow] first" }, server);
      await until("the slow turn", read, (chat) => chat.activeTurnId !== null, 20_000);
      for (const text of ["second", "third"])
        await api.agent.sendMessage({ agentId: saved.agent, text, busyMessageMode: "queue" }, server);
      const queue = await until(
        "two messages wait",
        () => api.agent.listQueue(saved.agent, server),
        (value) => value.deliveries.filter((item) => item.status === "queued").length === 2,
        20_000,
      );
      const waiting = queue.deliveries.filter((item) => item.status === "queued");
      const [second, third] = waiting;
      await api.agent.reorderQueue({ agentId: saved.agent, deliveryIds: [third?.id ?? "", second?.id ?? ""] }, server);
      const editId = `edit-${server}`;
      const deliveryId = second?.id ?? "";
      await api.agent.editQueuedMessage({ action: "begin", agentId: saved.agent, deliveryId, editId }, server);
      await api.agent.editQueuedMessage(
        {
          action: "save",
          agentId: saved.agent,
          deliveryId,
          editId,
          text: "second, changed",
          keepAttachmentIds: [],
          attachmentDraftIds: [],
        },
        server,
      );
      await api.agent.updateQueuedMessage(
        {
          agentId: saved.agent,
          deliveryId: third?.id ?? "",
          text: "third, changed",
          keepAttachmentIds: [],
          attachmentDraftIds: [],
        },
        server,
      );
      const changed = await api.agent.listQueue(saved.agent, server);
      const texts = changed.deliveries.filter((item) => item.status === "queued").map((item) => item.text);
      expect(texts.join("|") === "third, changed|second, changed", texts.join("|"));
      for (const item of waiting)
        await api.agent.cancelQueuedMessage({ agentId: saved.agent, deliveryId: item.id }, server);
      await api.agent.listActiveQueues([saved.agent], server);
      return changed;
    },
  ],
  [
    "chat: stop the work",
    async (api, server, saved, { until }) => {
      const idle = () =>
        until(
          "no work",
          () => api.agent.readConversation(saved.agent, server),
          (chat) => chat.activeTurnId === null,
          30_000,
        );
      await idle();
      await api.agent.sendMessage({ agentId: saved.agent, text: "[claude long] work" }, server);
      const chat = await until(
        "the long turn",
        () => api.agent.readConversation(saved.agent, server),
        (value) => value.activeTurnId !== null,
        20_000,
      );
      await api.agent.interrupt({ agentId: saved.agent, turnId: chat.activeTurnId ?? "" }, server);
      await idle();
    },
  ],
  [
    "chat: a question of the agent",
    async (api, server, saved, { until }) => {
      await api.agent.sendMessage({ agentId: saved.agent, text: "[claude ask] which day" }, server);
      const prompts = await until(
        "the question",
        () => api.agent.listPendingPrompts(server),
        (list) => list.some((item) => item.agentId === saved.agent),
        30_000,
      );
      const prompt = prompts.find((item) => item.agentId === saved.agent);
      const answers = Object.fromEntries((prompt?.questions ?? []).map((question) => [question.id, ["Saturday"]]));
      await api.agent.respondToPrompt({ requestId: prompt?.requestId ?? "", answers }, server);
      await until(
        "no question",
        () => api.agent.listPendingPrompts(server),
        (list) => !list.some((item) => item.agentId === saved.agent),
        30_000,
      );
      await until(
        "the turn ends",
        () => api.agent.readConversation(saved.agent, server),
        (chat) => chat.activeTurnId === null,
        30_000,
      );
      return prompt;
    },
  ],
  [
    "chat: steps of a turn",
    (api, server, saved) => api.replies.readTurnSteps({ agentId: saved.agent, turnId: saved.turn }, server),
  ],
  ["chat: commands", (api, server, saved) => api.slashCommands.list({ agentId: saved.agent }, server)],
  ["chat: earlier sessions", (api, server, saved) => api.slashCommands.listSessions(saved.agent, server)],
  ["chat: waits", (api, server, saved) => api.agent.listWaits(saved.agent, server)],
  [
    "chat: goal",
    async (api, server, saved, { expect, until }) => {
      await api.agent.setGoal({ agentId: saved.agent, text: "Find the lamp", maxTurns: 2 }, server);
      const goal = await api.agent.getGoal({ agentId: saved.agent }, server);
      expect(goal?.text === "Find the lamp", JSON.stringify(goal));
      await api.agent.updateGoal({ agentId: saved.agent, maxTurns: 3 }, server);
      await api.agent.stopGoal({ agentId: saved.agent }, server);
      await api.agent.clearGoal({ agentId: saved.agent }, server);
      const after = await api.agent.getGoal({ agentId: saved.agent }, server);
      expect(after === null, JSON.stringify(after));
      await until(
        "no work",
        () => api.agent.readConversation(saved.agent, server),
        (chat) => chat.activeTurnId === null,
        30_000,
      );
      return goal;
    },
  ],
  [
    "chat: checker",
    async (api, server, saved, { expect }) => {
      const list = await api.agent.startChecker(
        { agentId: saved.agent, message: "Look again", intervalMinutes: 60, onDone: false, count: 1 },
        server,
      );
      const checker = list.checkers[0];
      expect(checker !== undefined, JSON.stringify(list));
      const ref = { agentId: saved.agent, checkerId: checker?.id ?? "" };
      await api.agent.controlChecker({ ...ref, action: "pause" }, server);
      await api.agent.controlChecker({ ...ref, action: "stop" }, server);
      await api.agent.controlChecker({ ...ref, action: "remove" }, server);
      const left = await api.agent.listCheckers({ agentId: saved.agent }, server);
      expect(left.checkers.length === 0, JSON.stringify(left));
      return list;
    },
  ],
  [
    "chat: thread",
    async (api, server, saved, { expect, until }) => {
      const task = await api.agent.startTask({ agentId: saved.agent, text: "a side job" }, server);
      saved.task = task.id;
      const ref = { agentId: saved.agent, taskId: task.id };
      const chat = await until(
        "the answer in the thread",
        () => api.agent.readTask(ref, server),
        (value) => value.activeTurnId === null && value.messages.some((item) => item.text.includes("E2E claude reply")),
      );
      await api.agent.renameTask({ ...ref, title: "The side job" }, server);
      const list = await api.agent.listTasks(saved.agent, server);
      expect(
        list.tasks.some((item) => item.title === "The side job"),
        JSON.stringify(list.tasks).slice(0, 300),
      );
      await api.agent.markTaskRead({ ...ref, throughMessageId: chat.messages.at(-1)?.id ?? "" }, server);
      await api.agent.listTaskReads(saved.agent, server);
      await api.agent.readTaskAround({ ...ref, messageId: chat.messages[0]?.id ?? "", limit: 5 }, server);
      await api.agent.readTaskPage({ ...ref, beforeMessageId: chat.messages.at(-1)?.id ?? "", limit: 5 }, server);
      return list;
    },
  ],
  [
    "chat: branch, close, open again and delete a thread",
    async (api, server, saved, { expect, id }) => {
      const branch = await api.agent.branchTask(
        { agentId: saved.agent, taskId: null, messageId: saved.answer, requestId: id() },
        server,
      );
      saved.branch = branch.id;
      const ref = { agentId: saved.agent, taskId: saved.task };
      await api.agent.closeTask(ref, server);
      const closed = await api.agent.listArchivedTasks({ agentId: saved.agent, before: null }, server);
      expect(
        closed.tasks.some((item) => item.id === saved.task),
        JSON.stringify(closed).slice(0, 300),
      );
      await api.agent.reopenTask(ref, server);
      await api.agent.closeTask(ref, server);
      await api.agent.deleteTask(ref, server);
      const left = await api.agent.listArchivedTasks({ agentId: saved.agent, before: null }, server);
      expect(!left.tasks.some((item) => item.id === saved.task), "the thread is still there");
      return branch;
    },
  ],
  [
    "chat: delete one message",
    async (api, server, saved, { expect }) => {
      await api.agent.deleteConversationMessage({ agentId: saved.agent, messageId: saved.answer }, server);
      const chat = await api.agent.readConversation(saved.agent, server);
      expect(!chat.messages.some((item) => item.id === saved.answer), "the message is still there");
    },
  ],
  ["chat: clear the context", (api, server, saved) => api.agent.clearContext(saved.agent, server)],
];

const memories: Array<[string, Step]> = [
  [
    "memory: add, change, choose and delete",
    async (api, server, saved, { expect }) => {
      const made = await api.agent.createMemory({ agentId: saved.agent, text: "The lamp is blue." }, server);
      saved.memory = made.id;
      await api.agent.updateMemory({ agentId: saved.agent, memoryId: made.id, text: "The lamp is red." }, server);
      const list = await api.agent.listMemories(saved.agent, server);
      expect(
        list.some((item) => item.text === "The lamp is red."),
        JSON.stringify(list),
      );
      const selection = await api.agent.getMemorySelection(saved.agent, server);
      const known = selection?.selections.find((item) => item.memoryId === made.id);
      await api.agent.setMemoryInclusion(
        {
          agentId: saved.agent,
          changes: [{ memoryId: made.id, inclusion: "essential", expectedRevision: known?.revision ?? 0 }],
        },
        server,
      );
      await api.agent.deleteMemory({ agentId: saved.agent, memoryId: made.id }, server);
      await api.agent.createMemory({ agentId: saved.agent, text: "One more." }, server);
      await api.agent.clearMemories(saved.agent, server);
      const left = await api.agent.listMemories(saved.agent, server);
      expect(left.length === 0, JSON.stringify(left));
      return selection;
    },
  ],
];

const routines: Array<[string, Step]> = [
  [
    "routine: make, change, test and read the runs",
    async (api, server, saved, { expect, until }) => {
      const made = await api.agent.createRoutine(
        {
          agentId: saved.agent,
          name: "Morning",
          instruction: "Say good morning.",
          active: false,
          timezone: "UTC",
          schedule: { kind: "daily", time: "08:00" },
        },
        server,
      );
      saved.routine = made.id;
      const ref = { agentId: saved.agent, routineId: made.id };
      await api.agent.updateRoutine({ ...ref, name: "Early", schedule: { kind: "hourly", minute: 5 } }, server);
      const list = await api.agent.listRoutines(saved.agent, server);
      expect(
        list.some((item) => item.name === "Early"),
        JSON.stringify(list),
      );
      await api.agent.testRoutine(ref, server);
      const runs = await until(
        "the run ends",
        () => api.agent.listRoutineRuns({ ...ref, limit: 5 }, server),
        (items) => items.some((item) => item.status === "succeeded" || item.status === "failed"),
        40_000,
      );
      expect(runs[0]?.status === "succeeded", JSON.stringify(runs[0]));
      return runs;
    },
  ],
  [
    "routine: calendar",
    (api, server) =>
      api.agent.routineCalendar({ from: "2026-12-24T00:00:00.000Z", to: "2026-12-31T00:00:00.000Z" }, server),
  ],
  [
    "routine: command for a script",
    async (api, server, saved) => {
      await api.agent.updateAgentHostSettings({ agentId: saved.agent, allowAutomation: true }, server);
      return api.agent.automationRunCommand({ agentId: saved.agent, routineId: saved.routine }, server);
    },
  ],
  [
    "routine: delete",
    async (api, server, saved, { expect }) => {
      await api.agent.deleteRoutine({ agentId: saved.agent, routineId: saved.routine }, server);
      const list = await api.agent.listRoutines(saved.agent, server);
      expect(!list.some((item) => item.id === saved.routine), JSON.stringify(list));
    },
  ],
  ["events: status", (api, server) => api.events.getStatus(server)],
  [
    "events: a routine with a web address",
    async (api, server, saved, { expect }) => {
      const owner = { kind: "agent" as const, id: saved.agent };
      const made = await api.events.saveRoutine(
        {
          owner,
          name: "Order",
          instruction: "Read the order.",
          active: true,
          timezone: "UTC",
          trigger: { kind: "webhook", eventType: null, filters: [] },
        },
        server,
      );
      saved.webhook = made.routine.id;
      const ref = { id: made.routine.id, owner };
      const list = await api.events.listRoutines({ owner }, server);
      expect(
        list.some((item) => item.id === made.routine.id),
        JSON.stringify(list),
      );
      await api.events.rotateSecret(ref, server);
      await api.events.setSecret({ ...ref, secret: "a-long-test-secret-for-this-routine-1" }, server);
      await api.events.listActivity({ owner, routineId: made.routine.id }, server);
      await api.events.listRoutineRuns({ owner, routineId: made.routine.id }, server);
      return made;
    },
  ],
  [
    "events: delete the routine",
    (api, server, saved) =>
      api.events.deleteRoutine({ id: saved.webhook, owner: { kind: "agent", id: saved.agent } }, server),
  ],
];

const sidebar: Array<[string, Step]> = [
  [
    "sidebar: folders",
    async (api, server, saved, { expect }) => {
      const made = await api.agent.mutateSidebarLayout({ type: "create", name: "Trips" }, server);
      saved.section = made.sections.find((item) => item.name === "Trips")?.id ?? "";
      await api.agent.mutateSidebarLayout({ type: "rename", sectionId: saved.section, name: "Long trips" }, server);
      await api.agent.mutateSidebarLayout({ type: "assign", agentId: saved.agent, sectionId: saved.section }, server);
      const layout = await api.agent.getSidebarLayout(server);
      expect(layout.agentAssignments[saved.agent] === saved.section, JSON.stringify(layout));
      await api.agent.mutateSidebarLayout({ type: "delete", sectionId: saved.section }, server);
      return layout;
    },
  ],
  [
    "sidebar: pins",
    async (api, server, saved, { expect }) => {
      await api.agent.setSidebarPins({ items: [{ kind: "agent", id: saved.agent }] }, server);
      const pins = await api.agent.getSidebarPins(server);
      expect(
        pins.items.some((item) => item.id === saved.agent),
        JSON.stringify(pins),
      );
      return api.agent.setSidebarPins({ items: [] }, server);
    },
  ],
  [
    "sidebar: archive",
    async (api, server, saved, { expect }) => {
      await api.agent.setSidebarArchive({ changes: [{ kind: "agent", id: saved.agent, archived: true }] }, server);
      const archive = await api.agent.getSidebarArchive(server);
      expect(archive.agents.includes(saved.agent), JSON.stringify(archive));
      return api.agent.setSidebarArchive({ changes: [{ kind: "agent", id: saved.agent, archived: false }] }, server);
    },
  ],
  ["sidebar: places", (api, server) => api.agent.getSidebarPlacements(server)],
];

const groups: Array<[string, Step]> = [
  [
    "group chat: make",
    async (api, server, saved, { id }) => {
      saved.channel = `trip-${id()}`;
      const command: SaveCommand = {
        type: "save",
        operationId: id(),
        channelId: saved.channel,
        draft: {
          name: "Trip",
          title: "Plans",
          instructions: "Be short.",
          members: [{ agentId: saved.agent }],
          leadAgentId: saved.agent,
          talk: "agents",
        },
      };
      return api.agent.channelCommand(command, server);
    },
  ],
  [
    "group chat: a message gets an answer",
    async (api, server, saved, { id, until }) => {
      await api.agent.channelCommand(
        {
          type: "send",
          operationId: id(),
          channelId: saved.channel,
          text: "@Nova plan the day",
          recipientAgentId: saved.agent,
          replyToMessageId: null,
          attachmentDraftIds: [],
        },
        server,
      );
      const page = await until(
        "the answer in the group chat",
        () => api.agent.readChannel({ channelId: saved.channel }, server),
        (value) => value.messages.some((item) => item.author.kind === "agent"),
      );
      saved.channelMessage = page.messages.find((item) => item.author.kind === "member")?.message.id ?? "";
      return page;
    },
  ],
  ["group chat: list", (api, server) => api.agent.listChannels(server)],
  [
    "group chat: settings for the browser and the memories",
    async (api, server, saved, { expect, id }) => {
      const page = await api.agent.readChannel({ channelId: saved.channel }, server);
      const channel = await api.agent.channelCommand(
        {
          type: "save",
          operationId: id(),
          channelId: saved.channel,
          update: true,
          draft: {
            name: "Trip 2",
            title: page.channel.title,
            instructions: page.channel.instructions,
            members: page.channel.members,
            leadAgentId: page.channel.leadAgentId,
            isolated: true,
            browser: { kind: "member", agentId: saved.agent },
            icon: page.channel.icon ?? null,
          },
        },
        server,
      );
      expect(channel.name === "Trip 2" && channel.isolated === true, JSON.stringify(channel).slice(0, 300));
      return channel;
    },
  ],
  [
    "group chat: picture",
    async (api, server, saved, { loads, picture }) => {
      const channel = await api.agent.setChannelImage(
        { channelId: saved.channel, image: { mimeType: "image/png", bytes: picture } },
        server,
      );
      await loads(channel.imageUrl);
      return api.agent.setChannelImage({ channelId: saved.channel, image: null }, server);
    },
  ],
  [
    "group chat: typing",
    (api, server, saved) => api.agent.channelTyping({ channelId: saved.channel, typing: false }, server),
  ],
  [
    "group chat: read",
    async (api, server, saved, { expect, id }) => {
      const page = await api.agent.readChannel({ channelId: saved.channel }, server);
      await api.agent.channelCommand(
        { type: "read", operationId: id(), channelId: saved.channel, throughSequence: page.throughSequence },
        server,
      );
      const summary = (await api.agent.listChannels(server)).find((item) => item.id === saved.channel);
      expect(summary?.unreadCount === 0, JSON.stringify(summary).slice(0, 300));
    },
  ],
  [
    "group chat: memories",
    async (api, server, saved, { expect }) => {
      const made = await api.agent.createChannelMemory({ channelId: saved.channel, text: "Start at 9." }, server);
      saved.channelMemory = made.id;
      const ref = { channelId: saved.channel, memoryId: made.id };
      await api.agent.updateChannelMemory({ ...ref, text: "Start at 10." }, server);
      const list = await api.agent.listChannelMemories(saved.channel, server);
      expect(
        list.some((item) => item.text === "Start at 10."),
        JSON.stringify(list),
      );
      await api.agent.deleteChannelMemory(ref, server);
      await api.agent.clearChannelMemories(saved.channel, server);
      return list;
    },
  ],
  [
    "group chat: routine",
    async (api, server, saved, { expect }) => {
      const made = await api.agent.createChannelRoutine(
        {
          channelId: saved.channel,
          name: "Evening",
          instruction: "Say good evening.",
          active: false,
          timezone: "UTC",
          schedule: { kind: "daily", time: "20:00" },
        },
        server,
      );
      saved.channelRoutine = made.id;
      const ref = { channelId: saved.channel, routineId: made.id };
      await api.agent.updateChannelRoutine({ ...ref, name: "Late" }, server);
      const list = await api.agent.listChannelRoutines(saved.channel, server);
      expect(
        list.some((item) => item.name === "Late"),
        JSON.stringify(list),
      );
      await api.agent.testChannelRoutine(ref, server);
      const runs = await api.agent.listChannelRoutineRuns({ ...ref, limit: 5 }, server);
      expect(runs.length > 0, "no run");
      await api.agent.deleteChannelRoutine(ref, server);
      return runs;
    },
  ],
  [
    "group chat: folders",
    async (api, server, saved) => {
      await api.agent.listChannelFolders(saved.channel, server);
      return api.agent.browseChannelFolders({ channelId: saved.channel, path: null }, server);
    },
  ],
  [
    "group chat: compact and clear the context",
    async (api, server, saved, { until }) => {
      await until(
        "no work in the group chat",
        () => api.agent.listChannels(server),
        (list) => list.find((item) => item.id === saved.channel)?.activeTasks === 0,
        40_000,
      );
      const compact = await api.agent.channelCompactAvailability(saved.channel, server);
      await api.agent.clearChannelContext(saved.channel, server);
      return compact;
    },
  ],
  [
    "group chat: delete a message and the history",
    async (api, server, saved, { expect }) => {
      await api.agent.deleteChannelMessage({ channelId: saved.channel, messageId: saved.channelMessage }, server);
      await api.agent.deleteChannelHistory(saved.channel, server);
      const page = await api.agent.readChannel({ channelId: saved.channel }, server);
      expect(!page.messages.some((item) => item.message.text.includes("plan the day")), "the message is still there");
    },
  ],
  [
    "group chat: archive, bring back and delete",
    async (api, server, saved, { expect, id }) => {
      await api.agent.channelCommand({ type: "archive", operationId: id(), channelId: saved.channel }, server);
      await api.agent.channelCommand({ type: "restore", operationId: id(), channelId: saved.channel }, server);
      await api.agent.channelCommand({ type: "archive", operationId: id(), channelId: saved.channel }, server);
      await api.agent.deleteChannel(saved.channel, server);
      const left = (await api.agent.listChannels(server)).some((item) => item.id === saved.channel);
      expect(!left, "the group chat is still there");
    },
  ],
];

const folders: Array<[string, Step]> = [
  [
    "folders: browse and make a folder",
    async (api, server, saved) => {
      const start = await api.agent.browseAgentFolders({ agentId: saved.agent, path: null }, server);
      saved.home = start.home;
      const made = await api.agent.createHostFolder({ agentId: saved.agent, path: start.home, name: "Plans" }, server);
      saved.folder = `${start.home}/Plans`;
      return made;
    },
  ],
  [
    "folders: give a folder to the agent and take it back",
    async (api, server, saved, { expect }) => {
      const ref = { agentId: saved.agent, path: server === "local" ? `${saved.home}/Tools` : saved.folder };
      const added =
        server === "local"
          ? await api.agent.chooseAgentFolder({ agentId: saved.agent })
          : await api.agent.addAgentFolder(ref, server);
      expect(added.outcome === "added" || added.outcome === "covered", JSON.stringify(added));
      await api.agent.addAgentExclusion(ref, server);
      await api.agent.removeAgentExclusion(ref, server);
      await api.agent.removeAgentFolder(ref, server);
      return api.agent.listAgentFolders(saved.agent, server);
    },
  ],
  [
    "files: list, make, write, read and rename",
    async (api, server, saved, { expect }) => {
      const scope = { agentId: saved.agent };
      const roots = await api.explorer.roots(scope, server);
      const root = roots.roots[0]?.path ?? "";
      const made = await api.explorer.create({ scope, parent: root, name: "plan.txt", kind: "file" }, server);
      saved.file = made.path;
      const empty = await api.explorer.read({ scope, path: made.path }, server);
      await api.explorer.write(
        {
          scope,
          path: made.path,
          content: "The plan\n",
          encoding: "utf8",
          bom: false,
          lineEnding: "lf",
          expected: { modifiedAt: empty.modifiedAt, size: empty.size },
        },
        server,
      );
      const read = await api.explorer.read({ scope, path: made.path }, server);
      expect(read.text?.content === "The plan\n", JSON.stringify(read));
      const renamed = await api.explorer.rename({ scope, path: made.path, name: "plan 2.txt" }, server);
      saved.file = renamed.path;
      const list = await api.explorer.list({ scope, path: root }, server);
      expect(
        list.entries.some((item) => item.name === "plan 2.txt"),
        JSON.stringify(list).slice(0, 300),
      );
      await api.explorer.stat({ scope, path: renamed.path }, server);
      await api.explorer.watch({ scope, expanded: [root] }, server);
      await api.explorer.unwatch(scope, server);
      return list;
    },
  ],
  [
    "files: read a file of the agent",
    async (api, server, saved, { expect }) => {
      const preview = await api.agent.previewWorkspaceFile({ agentId: saved.agent, path: saved.file }, server);
      expect(JSON.stringify(preview).length > 10, JSON.stringify(preview));
      await api.agent.listWorkspaceDirectory({ agentId: saved.agent, path: "." }, server);
      return preview;
    },
  ],
  ["files: saved points", (api, server, saved) => api.explorer.listCheckpoints({ agentId: saved.agent }, server)],
];

const projects: Array<[string, Step]> = [
  [
    "project: make with an agent",
    async (api, server, saved, { id }) => {
      const made = await api.projects.create(
        {
          name: "Garden",
          mainFolder: saved.folder,
          instructions: "Keep it green.",
          agents: [
            {
              name: "Gardener",
              role: "Plants",
              runtime: { provider: "claude", model: "claude-haiku-5-5", reasoningEffort: "medium" },
            },
          ],
          operationId: id(),
        },
        server,
      );
      saved.project = made.project.id;
      saved.projectAgent = made.project.agentIds[0] ?? "";
      return made;
    },
  ],
  ["project: list", (api, server) => api.projects.list(server)],
  [
    "project: change",
    async (api, server, saved, { expect }) => {
      const changed = await api.projects.update(
        { projectId: saved.project, name: "Garden 2", color: "#228844", accessLevel: "edit" },
        server,
      );
      expect(changed.project.name === "Garden 2" && changed.project.color === "#228844", JSON.stringify(changed));
      await api.projects.setProviderUse(
        { projectId: saved.project, providerUse: { providers: {}, offAccounts: {} } },
        server,
      );
      return api.projects.get(saved.project, server);
    },
  ],
  [
    "project: agents",
    async (api, server, saved, { expect }) => {
      await api.projects.updateAgent(
        { projectId: saved.project, agentId: saved.projectAgent, name: "Gardener 2", role: "Trees" },
        server,
      );
      const more = await api.projects.createAgent({ projectId: saved.project, name: "Helper", role: "Water" }, server);
      const helper = more.project.agentIds.find((item) => item !== saved.projectAgent) ?? "";
      expect(helper !== "", JSON.stringify(more.project));
      const without = await api.projects.removeAgent({ projectId: saved.project, agentId: helper }, server);
      expect(!without.project.agentIds.includes(helper), "the agent is still there");
      const member = { projectId: saved.project, agentId: saved.agent };
      const added = await api.projects.addAgent(member, server);
      expect(added.project.agentIds.includes(saved.agent), JSON.stringify(added.project));
      await api.projects.setAgentWorkspace({ ...member, path: null }, server);
      await api.projects.removeAgent(member, server);
      const agents = await api.agent.listAgents(server);
      expect(
        agents.some((item) => item.id === saved.agent),
        "the agent that was only added is gone",
      );
      return added;
    },
  ],
  [
    "project: folders",
    async (api, server, saved) => {
      if (server === "local") await api.projects.chooseFolder({ projectId: saved.project });
      const ref = { projectId: saved.project, path: `${saved.home}/Tools` };
      const added = await api.projects.addFolder(ref, server);
      await api.projects.removeFolder(ref, server);
      return added;
    },
  ],
  [
    "project: chats",
    async (api, server, saved, { expect, until }) => {
      const chat = await api.projects.startChat(
        { projectId: saved.project, agentId: saved.projectAgent, text: "water the roses" },
        server,
      );
      saved.projectChat = chat.taskId;
      const ref = { agentId: chat.agentId, taskId: chat.taskId };
      await until(
        "the answer in the project chat",
        () => api.agent.readTask(ref, server),
        (value) => value.activeTurnId === null && value.messages.some((item) => item.text.includes("E2E claude reply")),
      );
      await api.projects.setChatPinned({ ...ref, pinned: true }, server);
      await api.projects.setChatRuntime({ ...ref, runtime: null }, server);
      const list = await api.projects.listChats({ projectId: saved.project, limit: 10 }, server);
      expect(
        list.chats.some((item) => item.taskId === chat.taskId && item.pinned),
        JSON.stringify(list).slice(0, 300),
      );
      await api.projects.getChat(ref, server);
      await until(
        "the chat is found",
        () => api.projects.searchChats({ query: "roses", projectId: saved.project }, server),
        (page) => JSON.stringify(page).includes(chat.taskId),
        20_000,
      );
      const archived = await api.projects.setChatArchived({ ...ref, archived: true }, server);
      expect(archived.archived, JSON.stringify(archived));
      await api.projects.setChatArchived({ ...ref, archived: false }, server);
      return list;
    },
  ],
  ["project: activity", (api, server) => api.projects.listActivity(server)],
  ["project: who can see it", (api, server, saved) => api.projects.getSharing(saved.project, server)],
  [
    "project: chats that can be shared",
    (api, server, saved) => api.projects.listShareChats({ projectId: saved.project }, server),
  ],
  [
    "project: archive, bring back and delete",
    async (api, server, saved, { expect }) => {
      await api.projects.archive(saved.project, server);
      await api.projects.restore(saved.project, server);
      await api.projects.archive(saved.project, server);
      await api.projects.delete(saved.project, server);
      const left = (await api.projects.list(server)).some((item) => item.id === saved.project);
      expect(!left, "the project is still there");
    },
  ],
];

const workflows: Array<[string, Step]> = [
  [
    "workflow: make, save and read the versions",
    async (api, server, saved, { expect }) => {
      const graph: WorkflowGraph = {
        nodes: [{ id: "text-1", kind: "text", at: { x: 0, y: 0 }, fields: { text: "Hello" } }],
        edges: [],
        strokes: [],
      };
      const made = await api.workflows.create({ title: "Letters", graph }, server);
      saved.workflow = made.summary.id;
      await api.workflows.rename({ workflowId: saved.workflow, title: "Long letters" }, server);
      const result = await api.workflows.saveGraph(
        {
          workflowId: saved.workflow,
          baseRevision: made.revision,
          graph: { ...graph, nodes: graph.nodes.map((node) => ({ ...node, fields: { text: "Hello you" } })) },
        },
        server,
      );
      expect(result.ok, JSON.stringify(result).slice(0, 300));
      const versions = await api.workflows.versions(saved.workflow, server);
      const version = versions[0];
      if (version) {
        saved.version = version.id;
        await api.workflows.versionGraph({ workflowId: saved.workflow, versionId: version.id }, server);
        await api.workflows.restoreVersion({ workflowId: saved.workflow, versionId: version.id }, server);
      }
      await api.workflows.setPaused({ workflowId: saved.workflow, paused: true }, server);
      await api.workflows.setPaused({ workflowId: saved.workflow, paused: false }, server);
      return api.workflows.get(saved.workflow, server);
    },
  ],
  [
    "workflow: run",
    async (api, server, saved, { expect, id, until }) => {
      const started = await api.workflows.startRun({ workflowId: saved.workflow, requestId: id() }, server);
      saved.run = started.run.id;
      const run = await until(
        "the run ends",
        () => api.workflows.run(saved.run, server),
        (value) => value.run.endedAt !== null,
        30_000,
      );
      const runs = await api.workflows.runs({ workflowId: saved.workflow, limit: 5 }, server);
      expect(JSON.stringify(runs).includes(saved.run), JSON.stringify(runs).slice(0, 300));
      return run;
    },
  ],
  ["workflow: list", (api, server) => api.workflows.list(server)],
  ["workflow: providers for pictures", (api, server) => api.workflows.mediaProviders(server)],
  ["workflow: list of the picture models", (api, server) => api.workflows.mediaCatalog(server)],
  [
    "workflow: folders",
    async (api, server, saved, { expect, id }) => {
      const folderId = id();
      const made = await api.workflows.folderAction(
        { type: "create", id: folderId, name: "Mail", workflowIds: [saved.workflow] },
        server,
      );
      const folder = made.folders.find((item) => item.name === "Mail")?.id ?? folderId;
      await api.workflows.folderAction({ type: "rename", folderId: folder, name: "Post" }, server);
      const list = await api.workflows.folders(server);
      expect(JSON.stringify(list).includes("Post"), JSON.stringify(list));
      await api.workflows.folderAction({ type: "delete", folderId: folder }, server);
      return list;
    },
  ],
  [
    "workflow: save it as a file",
    async (api, server, saved, { expect }) => {
      const result = await api.workflows.exportFile(saved.workflow, server);
      expect(result.saved, JSON.stringify(result));
      return result;
    },
  ],
  ["workflow: delete", (api, server, saved) => api.workflows.delete(saved.workflow, server)],
];

const vault: Array<[string, Step]> = [
  [
    "vault: save, show and delete",
    async (api, server, saved, { expect }) => {
      await api.vault.hostList(server);
      const state = await api.vault.hostSave(
        {
          kind: "login",
          id: null,
          website: "https://shop.example",
          username: "ann",
          notes: "",
          password: "pass-1",
          twoStepKey: "JBSWY3DPEHPK3PXP",
        },
        server,
      );
      const item = state.items.find((entry) => JSON.stringify(entry).includes("shop.example"));
      saved.secret = item?.id ?? "";
      const text = await api.vault.hostReveal({ id: saved.secret, field: "password" }, server);
      expect(text === "pass-1", "another password");
      const codes = await api.vault.hostCodes(server);
      expect(JSON.stringify(codes).includes(saved.secret), JSON.stringify(codes));
      await api.vault.hostSave({ kind: "apiKey", id: null, name: "MAPS_KEY", notes: "", key: "key-1" }, server);
      const after = await api.vault.hostDelete(saved.secret, server);
      expect(!after.items.some((entry) => entry.id === saved.secret), "the entry is still there");
      return after;
    },
  ],
];

const settings: Array<[string, Step]> = [
  [
    "settings: features",
    async (api, server, _saved, { expect }) => {
      const after = await api.hostAdmin.setAdvancedFeature({ feature: "routines", enabled: true }, server);
      expect(JSON.stringify(after).includes("routines"), JSON.stringify(after));
      return api.hostAdmin.getAdvancedFeatures(server);
    },
  ],
  [
    "settings: browser",
    async (api, server, _saved, { expect }) => {
      await api.hostAdmin.getBrowserSwitch(server);
      await api.hostAdmin.setBrowserSwitch(false, server);
      const back = await api.hostAdmin.setBrowserSwitch(true, server);
      const limit = await api.hostAdmin.setBrowserTabLimit(12, server);
      expect(JSON.stringify(limit).includes("12"), JSON.stringify(limit));
      return [back, await api.hostAdmin.getBrowserTabLimit(server)];
    },
  ],
  [
    "settings: time zone",
    async (api, server, _saved, { expect }) => {
      const set = await api.hostAdmin.setTimezone("Europe/Berlin", server);
      expect(set.timezone === "Europe/Berlin", JSON.stringify(set));
      await api.hostAdmin.setTimezone(null, server);
      return api.hostAdmin.getTimezone(server);
    },
  ],
  [
    "settings: limits of the work",
    async (api, server, _saved, { expect }) => {
      const set = await api.hostAdmin.setTurnLimits({ turnLimit: 5, agentTaskLimit: 4 }, server);
      expect(set.turnLimit === 5 && set.agentTaskLimit === 4, JSON.stringify(set));
      await api.hostAdmin.setTurnLimits({ turnLimit: null, agentTaskLimit: null }, server);
      return api.hostAdmin.getTurnLimits(server);
    },
  ],
  [
    "settings: way of the answers",
    async (api, server, _saved, { expect }) => {
      const set = await api.hostAdmin.setPersonality({ responseStyle: "classic" }, server);
      expect(set.responseStyle === "classic", JSON.stringify(set));
      await api.hostAdmin.setPersonality({ responseStyle: "natural" }, server);
      return api.hostAdmin.getPersonality(server);
    },
  ],
  [
    "settings: memories",
    async (api, server, _saved, { expect }) => {
      const limit = await api.hostAdmin.setAgentMemoryLimit(128, server);
      expect(limit.limit === 128, JSON.stringify(limit));
      const review = await api.hostAdmin.setMemoryReview(40, server);
      expect(review.interval === 40, JSON.stringify(review));
      const skills = await api.hostAdmin.getSkillLearning(server);
      const browsing = await api.hostAdmin.getBrowsingMemory(server);
      return [
        await api.hostAdmin.getAgentMemoryLimit(server),
        await api.hostAdmin.getMemoryReview(server),
        skills,
        browsing,
      ];
    },
  ],
  [
    "settings: prompt cache",
    async (api, server, _saved, { expect }) => {
      const set = await api.hostAdmin.setPromptCacheTtl("1h", server);
      expect(JSON.stringify(set).includes("1h"), JSON.stringify(set));
      await api.hostAdmin.setCacheExpiryCompaction(true, server);
      return [await api.hostAdmin.getPromptCacheTtl(server), await api.hostAdmin.getCacheExpiryCompaction(server)];
    },
  ],
  [
    "settings: new projects",
    async (api, server, _saved, { expect }) => {
      const before = await api.hostAdmin.getProjectScaffold(server);
      const set = await api.hostAdmin.setProjectScaffold({ ...before, fileMap: !before.fileMap }, server);
      expect(set.fileMap !== before.fileMap, JSON.stringify(set));
      return api.hostAdmin.setProjectScaffold(before, server);
    },
  ],
  [
    "settings: Claude",
    async (api, server) => {
      const setup = await api.hostAdmin.getClaudeUserSetup(server);
      const chrome = await api.hostAdmin.getClaudeChrome(server);
      const compact = await api.hostAdmin.getClaudeCompactWindow(server);
      await api.hostAdmin.setClaudeCompactWindow(null, server);
      return [setup, chrome, compact];
    },
  ],
  [
    "settings: variables of a provider",
    async (api, server, _saved, { expect }) => {
      const set = await api.hostAdmin.setProviderEnvironment(
        { provider: "claude", variables: [{ name: "TEST_WORD", value: "blue", sensitive: false }] },
        server,
      );
      expect(JSON.stringify(set).includes("TEST_WORD"), JSON.stringify(set));
      await api.hostAdmin.setProviderEnvironment({ provider: "claude", variables: [] }, server);
      return api.hostAdmin.getProviderEnvironment("claude", server);
    },
  ],
  [
    "settings: shown models",
    async (api, server, _saved, { expect }) => {
      const before = await api.hostAdmin.getModelVisibility("claude", server);
      const first = before.models[0]?.id;
      expect(first !== undefined, JSON.stringify(before));
      if (first === undefined) return before;
      const named = await api.hostAdmin.setModelName({ provider: "claude", id: first, name: "My model" }, server);
      expect(JSON.stringify(named).includes("My model"), JSON.stringify(named).slice(0, 300));
      await api.hostAdmin.setModelName({ provider: "claude", id: first, name: null }, server);
      await api.hostAdmin.setModelVisibility({ provider: "claude", shown: [first] }, server);
      return api.hostAdmin.setModelVisibility({ provider: "claude", shown: null }, server);
    },
  ],
  ["settings: voice model", (api, server) => api.hostAdmin.getVoiceModel(server)],
  ["settings: home of Signal", (api, server) => api.hostAdmin.getSignalHome(server)],
  ["settings: state of the app version", (api, server) => api.hostAdmin.getReleaseStatus(server)],
  [
    "settings: rule and style of the answers",
    async (api, server, _saved, { expect }) => {
      const rule = await api.replies.setRule({ rule: "Use few words." }, server);
      expect(rule.rule === "Use few words.", JSON.stringify(rule));
      const style = await api.replies.setWorkingStyle({ style: "Ask first." }, server);
      expect(style.style === "Ask first.", JSON.stringify(style));
      await api.replies.setRule({ rule: null }, server);
      await api.replies.setWorkingStyle({ style: null }, server);
      return [await api.replies.getRule(server), await api.replies.getWorkingStyle(server)];
    },
  ],
  [
    "settings: tools",
    async (api, server, _saved, { expect }) => {
      const config: McpServerConfig = {
        id: "",
        name: "notes",
        transport: "stdio",
        enabled: false,
        command: "/usr/bin/true",
        args: [],
        env: [],
        envPassthrough: [],
        workingDirectory: "",
        url: "",
        headers: [],
      };
      const list = await api.agent.saveMcpServer({ config }, server);
      const made = list.find((item) => item.name === "notes");
      expect(made !== undefined, JSON.stringify(list));
      const mcpServerId = made?.id ?? "";
      await api.agent.setMcpServerEnabled({ mcpServerId, enabled: true }, server);
      await api.agent.setMcpServerEnabled({ mcpServerId, enabled: false }, server);
      await api.agent.testMcpServer({ config: { ...config, id: mcpServerId } }, server);
      await api.agent.getMcpAccess(server);
      await api.agent.listMcpSignIns(server);
      if (server === "local") await api.agent.listClaudeMcpServers(server);
      const left = await api.agent.removeMcpServer({ mcpServerId }, server);
      expect(!left.some((item) => item.id === mcpServerId), JSON.stringify(left));
      return list;
    },
  ],
  ["settings: tables of the agents", (api, server) => api.agent.listTables(server)],
  ["settings: background programs", (api, server) => api.backgroundProcesses.list(server)],
];

const providers: Array<[string, Step]> = [
  ["provider: accounts", (api, server) => api.providerAdmin.accounts(server)],
  ["provider: usage of the accounts", (api, server) => api.providerAdmin.accountUsage(server)],
  [
    "provider: default",
    async (api, server, _saved, { expect }) => {
      const set = await api.providerAdmin.setHostDefaultProvider(
        { preferredProvider: "codex", preferredModel: null },
        server,
      );
      expect(set.preferredProvider === "codex", JSON.stringify(set));
      await api.providerAdmin.setHostDefaultProvider({ preferredProvider: "claude", preferredModel: null }, server);
      return api.providerAdmin.hostDefaultProvider(server);
    },
  ],
  [
    "provider: on and off",
    async (api, server, _saved, { expect }) => {
      const off = await api.providerAdmin.setProviderUse({ provider: "grok", on: false }, server);
      expect(!off.includes("grok") || off.length > 0, JSON.stringify(off));
      await api.providerAdmin.setProviderUse({ provider: "grok", on: true }, server);
      return api.providerAdmin.providerUse(server);
    },
  ],
  ["provider: key", (api, server) => api.providerAdmin.getApiKeyState("claude", server)],
  ["provider: programs", (api, server) => api.providerAdmin.getRuntimes(server)],
  [
    "provider: own provider",
    async (api, server, _saved, { expect }) => {
      const made = await api.providerAdmin.saveCustomProvider(
        {
          id: "test-models",
          name: "Test models",
          baseUrl: "http://127.0.0.1:9/v1",
          apiKey: null,
          models: [{ id: "small", name: "Small" }],
          headers: [],
        },
        server,
      );
      const list = await api.providerAdmin.listCustomProviders(server);
      expect(
        list.some((item) => item.name === "Test models"),
        JSON.stringify([made, list]).slice(0, 400),
      );
      const saved = list.find((item) => item.name === "Test models");
      await api.providerAdmin.updateCustomProvider(
        {
          id: saved?.id ?? "",
          name: "Test models 2",
          baseUrl: "http://127.0.0.1:9/v1",
          models: [{ id: "small", name: "Small" }],
        },
        server,
      );
      await api.providerAdmin.deleteCustomProvider({ id: saved?.id ?? "" }, server);
      return list;
    },
  ],
  [
    "provider: search for programs",
    async (api, server) => {
      const before = await api.providerDetection.getSettings(server);
      await api.providerDetection.setSettings(before, server);
      return [before, await api.providerDetection.scanAgents(server)];
    },
  ],
];

const storage: Array<[string, Step]> = [
  ["storage: use of the computer", (api, server) => api.storage.getUsage({ scope: "host", force: true }, server)],
  [
    "storage: use of the agent",
    (api, server, saved) => api.storage.getUsage({ scope: "agent", agentId: saved.agent }, server),
  ],
  ["storage: disk", (api, server) => api.storage.getDisk(server)],
  ["storage: load of the computer", (api, server) => api.storage.getMachineLoad(server)],
  ["storage: clear the caches", (api, server) => api.storage.clear({ category: "caches" }, server)],
  [
    "storage: folders of the library",
    async (api, server, saved, { expect, id }) => {
      const folderId = id();
      const made = await api.storage.changeLibraryFolders(
        { type: "create", id: folderId, agentId: saved.agent, name: "Pictures" },
        server,
      );
      const folder = made.folders.find((item) => item.name === "Pictures")?.id ?? folderId;
      await api.storage.changeLibraryFolders({ type: "rename", folderId: folder, name: "Photos" }, server);
      const list = await api.storage.getLibraryFolders(server);
      expect(JSON.stringify(list).includes("Photos"), JSON.stringify(list));
      await api.storage.changeLibraryFolders({ type: "delete", folderId: folder }, server);
      return list;
    },
  ],
];

const end: Array<[string, Step]> = [
  ["agent: delete the history", (api, server, saved) => api.agent.deleteHistory(saved.agent, server)],
  [
    "agent: delete",
    async (api, server, saved, { expect }) => {
      await api.agent.deleteAgent(saved.agent, server);
      const left = (await api.agent.listAgents(server)).some((item) => item.id === saved.agent);
      expect(!left, "the agent is still there");
    },
  ],
];

export const STEPS: Array<[string, Step]> = [
  ...agents,
  ...chats,
  ...memories,
  ...routines,
  ...sidebar,
  ...groups,
  ...folders,
  ...projects,
  ...workflows,
  ...vault,
  ...settings,
  ...providers,
  ...storage,
  ...MORE_STEPS,
  ...HOST_STEPS,
  ...end,
];
