import type { AgentProfileDraft, WorkflowGraph } from "@codebot/contracts/ipc";
import type { Step } from "./steps";

const work: Array<[string, Step]> = [
  [
    "work: a second agent",
    async (api, server, saved, { until }) => {
      const agent = await api.agent.createAgent(
        {
          name: "Ada",
          description: "Checks the work",
          avatarSeed: "ada",
          avatarHue: null,
          avatarColor: null,
          initialMessage: "Hello Ada.",
          provider: "codex",
          model: "gpt-5.5",
        },
        server,
      );
      saved.second = agent.id;
      return until(
        "the first answer of the second agent",
        () => api.agent.readConversation(agent.id, server),
        (chat) => chat.activeTurnId === null && chat.messages.some((item) => item.text.includes("E2E reply")),
      );
    },
  ],
  [
    "work: a person permits a command",
    async (api, server, saved, { expect, until }) => {
      if (server === "local") await api.agent.updateAgent({ agentId: saved.second, access: "workspace" }, server);
      else await api.agent.updateAgentAdminSettings({ agentId: saved.second, access: "workspace" }, server);
      const asked: Array<string | number> = [];
      const stop = api.agent.onScopedEvent(({ serverId, event }) => {
        if (serverId === server && event.type === "approval" && event.approval.agentId === saved.second)
          asked.push(event.approval.requestId);
      });
      await api.agent.sendMessage({ agentId: saved.second, text: "[ask kind=command] clean the build" }, server);
      await until(
        "the question about the command",
        async () => asked,
        (items) => items.length > 0,
        30_000,
      ).finally(stop);
      const requestId = asked[0] ?? "";
      const approval = await api.agent.readPendingApproval({ agentId: saved.second, requestId }, server);
      expect(approval?.command === "rm -rf build", JSON.stringify(approval));
      await api.agent.respondToApproval({ requestId, decision: "accept" }, server);
      await until(
        "the turn goes on",
        () => api.agent.readConversation(saved.second, server),
        (chat) => chat.activeTurnId === null && chat.messages.some((item) => item.text.includes("E2E asked")),
        30_000,
      );
      return approval;
    },
  ],
  [
    "work: a failed turn is seen",
    async (api, server, saved, { expect, until }) => {
      const failed: string[] = [];
      const stop = api.agent.onScopedEvent(({ serverId, event }) => {
        if (serverId !== server || event.type !== "turn-completed") return;
        if (event.agentId === saved.second && event.status === "failed") failed.push(event.turnId);
      });
      await api.agent.sendMessage({ agentId: saved.second, text: "[fail info=other] work" }, server);
      await until(
        "the failed turn",
        async () => failed,
        (items) => items.length > 0,
        30_000,
      ).finally(stop);
      await api.agent.acknowledgeFailedTurn({ agentId: saved.second, turnId: failed[0] ?? "" }, server);
      const after = await api.agent.getRuntimeSnapshot(server);
      const left = after?.failedTurns.filter((item) => item.agentId === saved.second) ?? [];
      expect(left.length === 0, JSON.stringify(left));
    },
  ],
  [
    "work: a waiting message goes into the running turn",
    async (api, server, saved, { until }) => {
      const read = () => api.agent.readConversation(saved.second, server);
      await api.agent.sendMessage({ agentId: saved.second, text: "[slow deltas=300 ms=100] [steers] count" }, server);
      const chat = await until("the slow turn", read, (value) => value.activeTurnId !== null, 30_000);
      const turnId = chat.activeTurnId ?? "";
      await api.agent.sendMessage({ agentId: saved.second, text: "count faster", busyMessageMode: "queue" }, server);
      const queue = await until(
        "the waiting message",
        () => api.agent.listQueue(saved.second, server),
        (value) => value.deliveries.some((item) => item.status === "queued"),
        20_000,
      );
      const deliveryId = queue.deliveries.find((item) => item.status === "queued")?.id ?? "";
      await api.agent.steerQueuedMessage({ agentId: saved.second, deliveryId, expectedTurnId: turnId }, server);
      await until(
        "the turn has the message",
        read,
        (value) => value.messages.some((item) => item.text.includes("[steered]")),
        20_000,
      );
      await api.agent.interrupt({ agentId: saved.second, turnId }, server);
      await until("no work", read, (value) => value.activeTurnId === null, 30_000);
    },
  ],
  [
    "work: a waiting message becomes a thread",
    async (api, server, saved, { until }) => {
      const read = () => api.agent.readConversation(saved.second, server);
      await api.agent.sendMessage({ agentId: saved.second, text: "[slow deltas=300 ms=100] count" }, server);
      const chat = await until("the slow turn", read, (value) => value.activeTurnId !== null, 30_000);
      await api.agent.sendMessage(
        { agentId: saved.second, text: "a job for a thread", busyMessageMode: "queue" },
        server,
      );
      const queue = await until(
        "the waiting message",
        () => api.agent.listQueue(saved.second, server),
        (value) => value.deliveries.some((item) => item.status === "queued"),
        20_000,
      );
      const deliveryId = queue.deliveries.find((item) => item.status === "queued")?.id ?? "";
      const task = await api.agent.runQueuedMessageAsTask({ agentId: saved.second, deliveryId }, server);
      await until(
        "the answer in the thread",
        () => api.agent.readTask({ agentId: saved.second, taskId: task.id }, server),
        (value) => value.activeTurnId === null && value.messages.some((item) => item.text.includes("E2E reply")),
        30_000,
      );
      await api.agent.interrupt({ agentId: saved.second, turnId: chat.activeTurnId ?? "" }, server);
      await until("no work", read, (value) => value.activeTurnId === null, 30_000);
      return task;
    },
  ],
  [
    "work: stop and compact a thread",
    async (api, server, saved, { until }) => {
      const task = await api.agent.startTask({ agentId: saved.agent, text: "[claude long] a long side job" }, server);
      const ref = { agentId: saved.agent, taskId: task.id };
      const read = () => api.agent.readTask(ref, server);
      await until("the thread works", read, (value) => value.activeTurnId !== null, 30_000);
      await api.agent.stopTask(ref, server);
      await until("the thread stops", read, (value) => value.activeTurnId === null, 30_000);
      await api.agent.sendMessage({ ...ref, text: "a short answer" }, server);
      await until(
        "the answer in the thread",
        read,
        (value) =>
          value.activeTurnId === null && value.messages.some((item) => item.text.includes("a short answer [done")),
        30_000,
      );
      await api.agent.compactTaskContext(ref, server);
      await until("the thread rests", read, (value) => value.activeTurnId === null, 30_000);
      await api.agent.closeTask(ref, server);
      await api.agent.deleteTask(ref, server);
      return task;
    },
  ],
  [
    "work: compact the context",
    async (api, server, saved, { until }) => {
      await api.agent.sendMessage({ agentId: saved.agent, text: "one more word" }, server);
      await until(
        "the answer before the context gets smaller",
        () => api.agent.readConversation(saved.agent, server),
        (chat) => chat.activeTurnId === null && chat.messages.some((item) => item.text.includes("one more word [done")),
      );
      const asked = () =>
        api.agent.compactContext(saved.agent, server).then(
          () => "",
          (error) => String(error),
        );
      const refused = await until("the agent rests", asked, (text) => !text.includes("Wait for the active turn"));
      if (refused !== "") throw new Error(refused);
      return until(
        "no work",
        () => api.agent.readConversation(saved.agent, server),
        (chat) => chat.activeTurnId === null,
        30_000,
      );
    },
  ],
  [
    "work: a question on the side",
    async (api, server, saved, { expect }) => {
      const first = await api.agent.askSideQuestion(
        { agentId: saved.agent, question: "which lamp is it", earlier: [] },
        server,
      );
      expect(first.includes("which lamp is it") || first.includes("E2E"), first);
      const earlier = [{ question: "which lamp is it", answer: first }];
      return api.agent.askSideQuestion({ agentId: saved.agent, question: "and the color", earlier }, server);
    },
  ],
  [
    "work: helpers in the background",
    async (api, server, saved, { expect, until }) => {
      if (server !== "local") return api.agent.stopSubagents({ agentId: saved.agent, taskIds: ["task"] }, server);
      await api.agent.sendMessage({ agentId: saved.agent, text: "[claude background] look at the logs" }, server);
      const snapshot = await until(
        "the program in the background",
        () => api.agent.getRuntimeSnapshot(server),
        (value) => (value?.backgroundProcesses ?? []).some((item) => item.agentId === saved.agent),
        30_000,
      );
      const program = snapshot?.backgroundProcesses?.find((item) => item.agentId === saved.agent);
      const helper = program?.id.replace("bash", "agent") ?? "";
      const text = await api.agent.readSubagentTranscript({ agentId: saved.agent, taskId: helper }, server).then(
        (transcript) => JSON.stringify(transcript),
        (error) => String(error),
      );
      expect(text.includes("steps") || text.includes("is not saved"), text);
      await api.agent.stopSubagents({ agentId: saved.agent, taskIds: [program?.id ?? ""] }, server);
      return program;
    },
  ],
  [
    "work: an idea for a new agent",
    async (api, server, _saved, { expect, id, until }) => {
      const draft: AgentProfileDraft = {
        name: "Milo",
        title: "Cook",
        description: "Finds recipes",
        avatarSeed: "milo",
        avatarHue: null,
        sectionId: null,
      };
      const made = await api.agent.saveProfile({ operationId: id(), draft, initialMessage: "Hello Milo." }, server);
      const agent = (await api.agent.listAgents(server)).find((item) => item.name === "Milo");
      expect(agent !== undefined, JSON.stringify(made));
      await until(
        "the first answer of the new agent",
        () => api.agent.readConversation(agent?.id ?? "", server),
        (chat) => chat.activeTurnId === null && chat.messages.length > 1,
      );
      await api.agent.deleteAgent(agent?.id ?? "", server);
      return made;
    },
  ],
  [
    "work: one setting of the session",
    async (api, server, saved, { expect }) => {
      const before = await api.agent.readAgentSessionSettings(saved.second, server);
      const option = before.options[0];
      if (option === undefined) return before;
      const value = option.type === "boolean" ? !option.currentValue : option.currentValue;
      const set = await api.agent.setAgentSessionSetting(
        { agentId: saved.second, settingId: option.id, value },
        server,
      );
      expect(option.id in set.overrides, JSON.stringify(set));
      return api.agent.resetAgentSessionSetting({ agentId: saved.second, settingId: option.id }, server);
    },
  ],
];

const places: Array<[string, Step]> = [
  [
    "places: the first pins of the sidebar",
    async (api, server, saved, { expect }) => {
      const before = await api.agent.getSidebarPins(server);
      const pins = await api.agent.setSidebarPins({ items: [{ kind: "agent", id: saved.second }] }, server);
      const seeded = await api.agent.seedSidebarPins({ items: before.items }, server);
      expect(pins.items.length === 1 && seeded.items.length === 1, JSON.stringify([before, pins, seeded]));
      return api.agent.setSidebarPins({ items: before.items }, server);
    },
  ],
  [
    "places: a folder of the sidebar inside another",
    async (api, server, _saved, { expect }) => {
      await api.agent.mutateSidebarLayout({ type: "create", name: "Outside" }, server);
      const layout = await api.agent.mutateSidebarLayout({ type: "create", name: "Inside" }, server);
      const outside = layout.sections.find((item) => item.name === "Outside")?.id ?? "";
      const inside = layout.sections.find((item) => item.name === "Inside")?.id ?? "";
      await api.agent.setSidebarPlacements(
        { placements: { [inside]: { parentId: outside, beforeSectionId: null } } },
        server,
      );
      const read = await api.agent.getSidebarPlacements(server);
      expect(read.placements[inside]?.parentId === outside, JSON.stringify(read));
      await api.agent.setSidebarPlacements({ placements: {} }, server);
      for (const sectionId of [inside, outside])
        await api.agent.mutateSidebarLayout({ type: "delete", sectionId }, server);
    },
  ],
];

const shares: Array<[string, Step]> = [
  [
    "shared: a group chat with a folder",
    async (api, server, saved, { expect, id, until }) => {
      const channelId = `folder-${id()}`;
      await api.agent.channelCommand(
        {
          type: "save",
          operationId: id(),
          channelId,
          draft: {
            name: "Work",
            title: "",
            instructions: "",
            members: [{ agentId: saved.agent }],
            leadAgentId: saved.agent,
          },
        },
        server,
      );
      const path = `${saved.home}/Tools`;
      if (server === "local") await api.agent.chooseChannelFolder(channelId);
      else await api.agent.addChannelFolder({ channelId, path }, server);
      const list = await api.agent.listChannelFolders(channelId, server);
      expect(JSON.stringify(list).includes("/Tools"), JSON.stringify(list));
      await api.agent.removeChannelFolder({ channelId, path }, server);
      await api.agent.channelCommand(
        {
          type: "send",
          operationId: id(),
          channelId,
          text: "@Nova say hello",
          recipientAgentId: saved.agent,
          replyToMessageId: null,
          attachmentDraftIds: [],
        },
        server,
      );
      await until(
        "the answer in the group chat",
        () => api.agent.readChannel({ channelId }, server),
        (page) => page.messages.some((item) => item.author.kind === "agent" && item.message.status === "completed"),
      );
      const idle = () =>
        until(
          "no work in the group chat",
          () => api.agent.listChannels(server),
          (items) => items.find((item) => item.id === channelId)?.activeTasks === 0,
          40_000,
        );
      await idle();
      await api.agent.compactChannelContext(channelId, server);
      await idle();
      await api.agent.channelCommand({ type: "archive", operationId: id(), channelId }, server);
      await api.agent.deleteChannel(channelId, server);
      return list;
    },
  ],
  [
    "shared: a table of an agent",
    async (api, server, saved, { expect, until }) => {
      await api.agent.sendMessage({ agentId: saved.second, text: "[tools marker=lamp] keep the word" }, server);
      const tables = await until(
        "the table",
        () => api.agent.listTables(server),
        (value) => JSON.stringify(value).includes("e2e_items"),
        40_000,
      );
      await until(
        "no work",
        () => api.agent.readConversation(saved.second, server),
        (chat) => chat.activeTurnId === null,
        30_000,
      );
      const memories = await api.agent.listMemories(saved.second, server);
      expect(JSON.stringify(memories).includes("E2E memory lamp"), JSON.stringify(memories));
      await api.agent.deleteTable({ name: "e2e_items" }, server);
      const after = JSON.stringify(await api.agent.listTables(server));
      expect(!after.includes("e2e_items"), after);
      return tables;
    },
  ],
  [
    "shared: a file of the shared folder",
    async (api, server, _saved, { expect }) => {
      const path = "Shared/team plan.md";
      const file = await api.agent.previewSharedFile({ path }, server);
      const text = new TextDecoder().decode(new Uint8Array(file.bytes ?? []));
      expect(text.includes("The plan of the team"), JSON.stringify(file));
      for (const action of ["open", "reveal", "download"] as const)
        if (server === "local" || action !== "reveal") await api.agent.openSharedFile({ path, action }, server);
      return file;
    },
  ],
  [
    "shared: open and save the files of a message",
    async (api, server, saved, { until, picture }) => {
      const place = server === "local" ? "own" : "joined";
      const names = ["one", "two", "three"].map((name) => `${name} on ${place}.png`);
      const drafts = await api.agent.importAttachmentData(
        names.map((name) => ({ name, mimeType: "image/png", bytes: picture })),
        server,
      );
      await api.agent.sendMessage(
        { agentId: saved.agent, text: "keep these", attachmentDraftIds: drafts.map((item) => item.id) },
        server,
      );
      const chat = await until(
        "the message with the files",
        () => api.agent.readConversation(saved.agent, server),
        (value) =>
          value.activeTurnId === null &&
          value.messages.some((item) => (item.attachments ?? []).some((file) => file.name === names[2])),
      );
      const files = chat.messages.flatMap((item) => item.attachments ?? []).filter((item) => names.includes(item.name));
      await api.agent.openAttachment({ attachmentId: files[0]?.id ?? "", action: "open", size: 0 }, server);
      const attachments = files.map((item) => ({ id: item.id, name: item.name }));
      await api.agent.downloadAttachments({ attachments }, server);
      return files;
    },
  ],
  [
    "shared: open and save a file of the agent",
    async (api, server, saved) => {
      const file = { agentId: saved.agent, path: saved.file };
      await api.agent.openWorkspaceFile({ ...file, action: "open" }, server);
      await api.agent.openWorkspaceFile({ ...file, action: "download" }, server);
    },
  ],
  [
    "shared: changes in a git folder",
    async (api, server, saved, { expect }) => {
      const root = `${saved.home}/Tools`;
      const scope = { agentId: saved.agent };
      await api.explorer.roots(scope, server);
      if (server === "local") await api.agent.chooseAgentFolder({ agentId: saved.agent });
      else await api.agent.addAgentFolder({ agentId: saved.agent, path: root }, server);
      const roots = await api.explorer.roots(scope, server);
      expect(JSON.stringify(roots).includes("/Tools"), JSON.stringify(roots));
      const status = await api.explorer.gitStatus({ scope, root, ignored: false }, server);
      const path = status.files.find((item) => item.path.endsWith("notes.txt"))?.path ?? "";
      expect(path !== "", JSON.stringify(status));
      const log = await api.explorer.gitLog({ scope, root, skip: 0, limit: 10 }, server);
      const hash = log.commits[0]?.hash ?? "";
      expect(hash !== "", JSON.stringify(log));
      const files = await api.explorer.gitCommitFiles({ scope, root, hash }, server);
      const diff = await api.explorer.gitDiff({ scope, root, path, hash: null, originalPath: null }, server);
      expect(
        diff.original?.includes("first") === true && diff.modified?.includes("second") === true,
        JSON.stringify(diff),
      );
      await api.agent.removeAgentFolder({ agentId: saved.agent, path: root }, server);
      return [status, log, files, diff];
    },
  ],
  [
    "shared: a stored file is deleted",
    async (api, server, saved, { expect }) => {
      const usage = await api.storage.getUsage({ scope: "agent", agentId: saved.agent, force: true }, server);
      const file = usage?.files.find((item) => item.deletable);
      expect(file !== undefined, JSON.stringify(usage?.files).slice(0, 400));
      await api.storage.openFile({ fileId: file?.id ?? "", action: "open" }, server);
      await api.storage.deleteFile({ fileId: file?.id ?? "" }, server);
      const after = await api.storage.getUsage({ scope: "agent", agentId: saved.agent, force: true }, server);
      expect(!after?.files.some((item) => item.id === file?.id), "the file is still there");
      return file;
    },
  ],
  ["shared: values of the computer", (api, server) => api.storage.getMachineMetrics(server)],
];

const flows: Array<[string, Step]> = [
  [
    "flow: questions, single steps and stop",
    async (api, server, saved, { expect, id, until }) => {
      const graph: WorkflowGraph = {
        nodes: [
          { id: "start", kind: "trigger", at: { x: 0, y: 0 }, fields: { trigger: "webhook" } },
          { id: "text", kind: "prompt", at: { x: 300, y: 0 }, fields: { text: "Draft" } },
          { id: "ask", kind: "approval", at: { x: 600, y: 0 }, fields: { question: "Go on?" } },
          { id: "worker", kind: "agent", at: { x: 900, y: 0 }, fields: { agentId: saved.agent, task: "Say yes." } },
        ],
        edges: [
          { id: "start>ask", from: "start", to: "ask", type: "text" },
          { id: "text>ask", from: "text", to: "ask", type: "text" },
          { id: "ask>worker", from: "ask", to: "worker", type: "text" },
        ],
        strokes: [],
      };
      const made = await api.workflows.create({ title: "Questions", graph }, server);
      const workflowId = made.summary.id;
      const secret = await api.workflows.rotateWebhookSecret({ workflowId, nodeId: "start" }, server);
      expect(secret.secret.length > 10, "no secret");
      const asked = async () => {
        const started = await api.workflows.startRun({ workflowId, requestId: id() }, server);
        const read = () => api.workflows.run(started.run.id, server);
        const run = await until(
          "the question of the workflow",
          read,
          (value) => value.steps.some((item) => item.status === "approval"),
          30_000,
        );
        return { runId: started.run.id, read, stepId: run.steps.find((item) => item.status === "approval")?.id ?? "" };
      };
      const first = await asked();
      await api.workflows.decide({ stepId: first.stepId, approved: true }, server);
      const done = await until("the run ends", first.read, (value) => value.run.endedAt !== null, 60_000);
      const worker = done.steps.find((item) => item.nodeId === "worker");
      expect(worker?.status === "done", JSON.stringify(done.steps).slice(0, 500));
      await api.workflows.stepSettings(worker?.id ?? "", server);
      const second = await asked();
      await api.workflows.stopRun(second.runId, server);
      const stopped = await until("the run stops", second.read, (value) => value.run.endedAt !== null, 30_000);
      expect(stopped.run.status === "stopped", JSON.stringify(stopped.run));
      const single = await api.workflows.runStep({ workflowId, nodeId: "ask", requestId: id() }, server);
      await api.workflows.stopStep(single.id, server);
      const again = await api.workflows.retryStep({ stepId: single.id, requestId: id() }, server);
      await api.workflows.stopStep(again.id, server);
      if (server === "local") expect((await api.workflows.exportFile(workflowId, server)).saved, "no file");
      await api.workflows.delete(workflowId, server);
      return done;
    },
  ],
  [
    "flow: price of a picture",
    async (api, server) => [await api.workflows.mediaCredits(server), await api.workflows.githubCatalog(server)],
  ],
  [
    "flow: a test event of a web address",
    async (api, server, saved, { expect, until }) => {
      const owner = { kind: "agent" as const, id: saved.agent };
      const made = await api.events.saveRoutine(
        {
          owner,
          name: "Order 2",
          instruction: "Read the order.",
          active: true,
          timezone: "UTC",
          trigger: { kind: "webhook", eventType: null, filters: [] },
        },
        server,
      );
      const ref = { id: made.routine.id, owner };
      const test = await api.events.sendTestEvent(ref, server);
      expect(test.status === "started", JSON.stringify(test));
      const secret = await api.events.giveSecretToAgent(ref, server);
      const removed = () =>
        api.events.deleteRoutine(ref, server).then(
          () => "",
          (error) => String(error),
        );
      const refused = await until("the run has its turn", removed, (text) => !text.includes("is still starting"));
      expect(refused === "", refused);
      return [test, secret];
    },
  ],
];

const computer: Array<[string, Step]> = [
  [
    "computer: name, color and picture",
    async (api, server, _saved, { expect, loads, picture }) => {
      const before = (await api.servers.list()).find((item) => item.id === server);
      const changed = await api.hostAdmin.updateIdentity(
        {
          serverName: "Garden House",
          logo: { mimeType: "image/png", bytes: picture },
          appearance: { shape: "cercle", color: "#336699" },
        },
        server,
      );
      expect(changed.name === "Garden House" && changed.appearance?.color === "#336699", JSON.stringify(changed));
      await loads(changed.logoUrl);
      const listed = (await api.servers.list()).find((item) => item.id === server);
      expect(listed?.name === "Garden House", JSON.stringify(listed));
      return api.hostAdmin.updateIdentity({ serverName: before?.name ?? "Host", logo: null, appearance: null }, server);
    },
  ],
  [
    "computer: what the agents learn and remember",
    async (api, server, _saved, { expect }) => {
      const learning = await api.hostAdmin.getSkillLearning(server);
      const other = learning.choices.find((item) => item !== learning.mode) ?? learning.mode;
      const set = await api.hostAdmin.setSkillLearning(other, server);
      expect(set.mode === other, JSON.stringify(set));
      await api.hostAdmin.setSkillLearning(learning.mode, server);
      await api.hostAdmin.setBrowsingMemory(true, server);
      const browsing = await api.hostAdmin.getBrowsingMemory(server);
      expect(JSON.stringify(browsing).includes("true"), JSON.stringify(browsing));
      await api.hostAdmin.setBrowsingMemory(false, server);
      return [set, browsing];
    },
  ],
  [
    "computer: the setup of Claude",
    async (api, server) => {
      const setup = await api.hostAdmin.setClaudeUserSetup(true, server);
      await api.hostAdmin.setClaudeUserSetup(false, server);
      const chrome = await api.hostAdmin.setClaudeChrome(true, server);
      await api.hostAdmin.setClaudeChrome(false, server);
      return [setup, chrome];
    },
  ],
  [
    "computer: warnings about its load",
    async (api, server, _saved, { expect }) => {
      const before = await api.hostAdmin.getMachineAlerts(server);
      const set = await api.hostAdmin.setMachineAlerts({ ...before, diskPercent: 93 }, server);
      expect(set.diskPercent === 93, JSON.stringify(set));
      return api.hostAdmin.setMachineAlerts(before, server);
    },
  ],
  [
    "computer: rights for the tools",
    async (api, server, _saved, { expect }) => {
      const list = await api.agent.saveMcpServer(
        {
          config: {
            id: "",
            name: "words",
            transport: "stdio",
            enabled: false,
            command: "/usr/bin/true",
            args: [],
            env: [],
            envPassthrough: [],
            workingDirectory: "",
            url: "",
            headers: [],
          },
        },
        server,
      );
      const mcpServerId = list.find((item) => item.name === "words")?.id ?? "";
      const all = await api.agent.listMcpServers(server);
      expect(
        all.some((item) => item.id === mcpServerId),
        JSON.stringify(all),
      );
      const before = await api.agent.getMcpAccess(server);
      const after = await api.agent.setMcpAccess(
        {
          revision: before.revision,
          mcpServerId,
          access: { agents: [], everyone: "none", roles: {} },
        },
        server,
      );
      expect(after.revision > before.revision, JSON.stringify([before, after]));
      await api.agent.removeMcpServer({ mcpServerId }, server);
      return after;
    },
  ],
  [
    "computer: data of the browser",
    async (api, server, saved) => api.agent.clearBrowserData({ agentId: saved.agent }, server),
  ],
  [
    "computer: apps for messages",
    async (api, server) => {
      const seen = [];
      for (const platform of ["telegram", "discord", "slack"] as const)
        seen.push(await api.messaging.hostOverview({ platform }, server));
      return seen;
    },
  ],
  ["computer: GitHub", (api, server) => api.githubConnector.hostStatus(server)],
  [
    "computer: the order of the accounts",
    async (api, server, _saved, { expect }) => {
      const pools = async () => (await api.providerAdmin.accounts(server)).pools ?? [];
      await api.providerAdmin.setAccountPool({ provider: "codex", enabled: true, leftOut: [] }, server);
      const on = await pools();
      expect(
        on.some((item) => item.provider === "codex"),
        JSON.stringify(on),
      );
      await api.providerAdmin.setAccountPool({ provider: "codex", enabled: false, leftOut: [] }, server);
      return [on, await api.providerAdmin.usageResets("codex", server)];
    },
  ],
  [
    "computer: settings of one account",
    async (api, server, _saved, { expect }) => {
      const ref = { provider: "claude" as const, accountId: "default" };
      const set = await api.hostAdmin.setProviderInstance(
        { ...ref, variables: [], cliPath: null, launchArguments: ["--verbose"] },
        server,
      );
      expect(set.launchArguments.includes("--verbose"), JSON.stringify(set));
      await api.hostAdmin.setProviderInstance({ ...ref, variables: [], cliPath: null, launchArguments: [] }, server);
      return api.hostAdmin.getProviderInstance(ref, server);
    },
  ],
  [
    "computer: accounts that a person lends",
    async (api, server) => {
      const pool = await api.hostBorrow.setPool({ provider: "claude", enabled: false, rule: null }, server);
      const overview = await api.hostBorrow.getOverview(server);
      return [pool, overview, await api.hostBorrow.stopAll(server)];
    },
  ],
  [
    "computer: the roles of the agents",
    async (api, server, saved, { expect, id }) => {
      const before = await api.hostAdmin.getAgentAccess(server);
      const kept = { everyone: before.everyone ?? {}, roles: before.roles ?? [] };
      expect(before.mine[saved.agent] === "manage", JSON.stringify(before.mine));
      const role = { id: id(), name: "Helpers", agents: { [saved.agent]: "view" as const }, memberIds: [] };
      const change = { ...kept, revision: before.revision, roles: [...kept.roles, role] };
      const made = await api.hostAdmin.setAgentAccess(change, server);
      expect(made.roles?.some((item) => item.id === role.id) === true, JSON.stringify(made));
      const again = await api.hostAdmin.setAgentAccess(change, server).then(
        () => "saved",
        (error) => String(error),
      );
      expect(again.includes("Someone changed the roles"), again);
      const after = await api.hostAdmin.setAgentAccess({ ...kept, revision: made.revision }, server);
      expect(after.roles?.some((item) => item.id === role.id) === false, JSON.stringify(after));
      return made;
    },
  ],
  [
    "computer: app version",
    async (api, server) => {
      const status = await api.hostAdmin.getUpdateStatus(server);
      return [status, await api.hostAdmin.setUpdateSettings({ autoDownload: status.autoDownload }, server)];
    },
  ],
  [
    "computer: the vault starts again",
    async (api, server, _saved, { expect }) => {
      await api.vault.hostSave({ kind: "apiKey", id: null, name: "MAPS_KEY_2", notes: "", key: "key-2" }, server);
      const state = await api.vault.hostReset(server);
      expect(state.items.length === 0, JSON.stringify(state).slice(0, 300));
      return state;
    },
  ],
];

export const NETWORK_STEPS: Array<[string, Step]> = [
  [
    "network: a skill of GitHub",
    async (api, server, saved, { expect }) => {
      const source = await api.agent.readGithubSkills("https://github.com/anthropics/skills", server);
      const skill = source.skills.find((item) => item.slug.includes("brand")) ?? source.skills[0];
      const skillId = skill?.id ?? "";
      expect(skillId !== "", JSON.stringify(source).slice(0, 300));
      const agentId = saved.agent;
      const own = server === "local";
      const made = own
        ? await api.skills.install({ agentId, skillId })
        : await api.agent.installAgentSkill({ agentId, skillId }, server);
      const list = () => (own ? api.skills.listInstalled(agentId) : api.agent.listAgentSkills(agentId, server));
      const found = (await list()).find((item) => item.skillId === made.skillId);
      expect(found !== undefined, JSON.stringify(await list()));
      const change = { agentId, skillId: made.skillId };
      const off = own
        ? await api.skills.setEnabled({ ...change, enabled: false })
        : await api.agent.setAgentSkillEnabled({ ...change, enabled: false }, server);
      expect(off.enabled === false, JSON.stringify(off));
      if (own) await api.skills.uninstall(change);
      else await api.agent.uninstallAgentSkill(change, server);
      const after = await list();
      expect(!after.some((item) => item.skillId === made.skillId), JSON.stringify(after));
      return [source, made, off];
    },
  ],
];

export const MORE_STEPS: Array<[string, Step]> = [...work, ...places, ...shares, ...flows, ...computer];
