import type { SaveEventRoutineInput } from "@codebot/contracts/ipc";
import type { Step } from "./steps";

export const HOST_STEPS: Array<[string, Step]> = [
  [
    "leftover: the settings and a job of the person",
    async (api, server, saved, { expect }) => {
      const before = await api.leftover.overview(server);
      const settings = { ...before.settings, minLeftPercent: 40, resetWithinHours: 12 };
      const changed = await api.leftover.saveSettings(settings, server);
      expect(changed.settings.minLeftPercent === 40, JSON.stringify(changed.settings));
      const added = await api.leftover.addJob({ prompt: "Clean the tests.", agentId: saved.agent }, server);
      const job = added.jobs.find((item) => item.prompt === "Clean the tests.");
      expect(job !== undefined, JSON.stringify(added.jobs));
      const left = await api.leftover.removeJob({ jobId: job?.id ?? "" }, server);
      expect(!left.jobs.some((item) => item.id === job?.id), JSON.stringify(left.jobs));
      await api.leftover.saveSettings(before.settings, server);
      return added;
    },
  ],
  [
    "customers: add, change, pay and delete",
    async (api, server, _saved, { expect }) => {
      const kept = await api.crm.settings(server);
      await api.crm.setSettings({ enabled: true }, server);
      const made = await api.crm.apply(
        { kind: "customer-create", customer: { name: "Blue Garden", currency: "EUR" } },
        server,
      );
      const customerId = (made.ok && made.id) || "";
      const find = async () => {
        const page = await api.crm.customers({}, server);
        return page.customers.find((item) => item.id === customerId);
      };
      const first = await find();
      expect(first?.name === "Blue Garden", JSON.stringify(first));
      const patch = { contactName: "Ann" };
      const baseRevision = first?.revision ?? 0;
      const changed = await api.crm.apply({ kind: "customer-update", customerId, patch, baseRevision }, server);
      expect(changed.ok && (await find())?.contactName === "Ann", JSON.stringify(changed));
      const old = await api.crm.apply({ kind: "customer-update", customerId, patch, baseRevision }, server);
      expect(!old.ok, "a change of an old state was taken");
      const payment = { customerId, label: "Garden plan", amountMinor: 12_000, dueOn: "2026-12-01" };
      await api.crm.apply({ kind: "payment-create", payment }, server);
      const payments = await api.crm.payments({ state: "open", customerId }, server);
      const activity = await api.crm.activity({ customerId }, server);
      const overview = await api.crm.overview(server);
      expect(payments.payments.length === 1, JSON.stringify(payments));
      await api.crm.apply({ kind: "customer-delete", customerId }, server);
      expect((await find()) === undefined, "the customer is still there");
      await api.crm.setSettings(kept, server);
      return [first, payments, activity, overview];
    },
  ],
  [
    "programs: an agent program of the person",
    async (api, server, _saved, { expect }) => {
      const program = {
        id: "test-program",
        name: "Test program",
        command: "test-program-that-is-not-there",
        args: ["--acp"],
        env: [],
        usagePrompt: null,
      };
      const made = await api.customAgents.save(program, server);
      const list = await api.customAgents.list(server);
      expect(
        list.some((item) => item.id === program.id && item.args[0] === "--acp"),
        JSON.stringify(list),
      );
      const after = await api.customAgents.delete({ id: program.id }, server);
      expect(!after.agents.some((item) => item.id === program.id), JSON.stringify(after));
      return made;
    },
  ],
  [
    "programs: the registry",
    async (api, server) => [await api.acpRegistry.installed(server), await api.acpRegistry.status(server)],
  ],
  [
    "routine: the place for its results",
    async (api, server, saved, { expect }) => {
      const made = await api.agent.createRoutine(
        {
          agentId: saved.agent,
          name: "Report",
          instruction: "Write the report.",
          active: false,
          timezone: "UTC",
          schedule: { kind: "daily", time: "09:00" },
        },
        server,
      );
      const routine = { agentId: saved.agent, routineId: made.id };
      const places = await api.routineResults.options(server);
      const chosen = await api.routineResults.destination(routine, server);
      expect(chosen === null, JSON.stringify(chosen));
      const none = await api.routineResults.setDestination({ ...routine, destination: null }, server);
      await api.agent.deleteRoutine(routine, server);
      return [places, none];
    },
  ],
  [
    "events: too many and missed runs",
    async (api, server, saved, { expect }) => {
      const owner = { kind: "agent" as const, id: saved.agent };
      const input: SaveEventRoutineInput = {
        owner,
        name: "Night work",
        instruction: "Look at the list.",
        active: true,
        timezone: "UTC",
        trigger: { kind: "webhook", eventType: null, filters: [] },
        limitPolicy: "skip",
        missedPolicy: "skip",
      };
      const { routine } = await api.events.saveRoutine(input, server);
      const list = await api.events.listRoutines({ owner }, server);
      const kept = list.find((item) => item.id === routine.id);
      expect(kept?.limitPolicy === "skip" && kept.missedPolicy === "skip", JSON.stringify(kept));
      const runs = await api.events.listRoutineRuns({ owner, routineId: routine.id }, server);
      await api.events.deleteRoutine({ id: routine.id, owner }, server);
      return [kept, runs];
    },
  ],
  [
    "import: the agents of another app",
    async (api, server, _saved, { expect }) => {
      const preview = await api.agentImport.choose(server);
      const found = preview?.agents[0];
      const counts = [found?.skillCount, found?.routineCount, found?.memoryCount, found?.fileCount];
      expect(found?.name === "Robin" && counts.join() === "1,1,1,2", JSON.stringify(preview));
      const input = { token: preview?.token ?? "", keys: ["robin"], channelKeys: ["garden"] };
      const result = await api.agentImport.apply(input, server);
      const agentId = result.agents[0]?.id ?? "";
      const complete = result.skipped.length === 0 && result.skippedChannels.length === 0;
      expect(result.agents[0]?.name === "Robin" && complete, JSON.stringify(result));
      const folder = await api.agent.listWorkspaceDirectory({ agentId, path: "imported" }, server);
      expect(JSON.stringify(folder).includes("plants.bin"), JSON.stringify(folder));
      const [routine] = await api.agent.listRoutines(agentId, server);
      const [memory] = await api.agent.listMemories(agentId, server);
      expect(routine?.name === "Water" && memory?.text === "Likes roses.", JSON.stringify([routine, memory]));
      const again = await api.agentImport.apply(input, server).catch((error: unknown) => String(error));
      expect(typeof again === "string" && again.includes("no longer open"), JSON.stringify(again));
      const closed = await api.agentImport.choose(server);
      await api.agentImport.discard(closed?.token ?? "", server);
      await api.agent.deleteChannel(result.channels[0]?.id ?? "", server);
      await api.agent.deleteAgent(agentId, server);
      return [preview, result];
    },
  ],
  [
    "import: the agents of Hermes",
    async (api, server, _saved, { expect }) => {
      const preview = await api.agentImport.readHermes(server);
      const profile = preview?.profiles[0];
      expect(profile?.key === "default" && profile.items.length > 0, JSON.stringify(preview));
      const input = { token: preview?.token ?? "", profiles: [{ key: "default", allow: [] }] };
      const result = await api.agentImport.applyHermes(input, server);
      const agentId = result.agents[0]?.id ?? "";
      expect(agentId !== "" && result.skipped.length === 0, JSON.stringify(result));
      const again = await api.agentImport.readHermes(server);
      expect(again?.profiles[0]?.agent?.id === agentId, JSON.stringify(again));
      await api.agentImport.discardHermes(again?.token ?? "", server);
      await api.agent.deleteAgent(agentId, server);
      return [preview, result];
    },
  ],
  [
    "transfer: what is here, and a file of it",
    async (api, server, saved, { expect }) => {
      const summary = await api.instanceTransfer.summary(server);
      const agent = summary.agents.find((item) => item.id === saved.agent);
      expect(agent?.name !== undefined && agent.fileCount > 0, JSON.stringify(summary));
      const choice = { agentIds: [saved.agent], includeFiles: true, includeSettings: true };
      const parts = { includeHistory: true, includeChannelMessages: true, includeServerPreferences: true };
      const file = await api.instanceTransfer.export({ ...choice, ...parts }, server);
      expect(file.saved && /^codebot-transfer-.+\.zip$/u.test(file.fileName ?? ""), JSON.stringify(file));
      return [summary, file];
    },
  ],
  [
    "transfer: an agent goes to the other computer and comes back",
    async (api, server, _saved, { expect }) => {
      const preview = await api.agentImport.choose(server);
      const input = { token: preview?.token ?? "", keys: ["robin"], channelKeys: [] };
      const made: Array<[string, string]> = [];
      const look = async (agentId: string, place: string) => {
        made.push([agentId, place]);
        const folder = JSON.stringify(await api.agent.listWorkspaceDirectory({ agentId, path: "imported" }, place));
        const [routine] = await api.agent.listRoutines(agentId, place);
        const [memory] = await api.agent.listMemories(agentId, place);
        expect(folder.includes("plants.bin"), folder);
        expect(routine?.name === "Water" && memory?.text === "Likes roses.", JSON.stringify([routine, memory]));
      };
      try {
        const first = await api.agentImport.apply(input, server);
        await look(first.agents[0]?.id ?? "", server);
        const agentIds = first.agents.map((agent) => agent.id);
        const away = await api.instanceTransfer.copy({ fromServerId: server, agentIds }, "local");
        expect(away.agents[0]?.name === "Robin" && away.skipped.length === 0, JSON.stringify(away));
        await look(away.agents[0]?.id ?? "", "local");
        const copies = away.agents.map((agent) => agent.id);
        const back = await api.instanceTransfer.copy({ fromServerId: "local", agentIds: copies }, server);
        expect(back.agents[0]?.name === "Robin" && back.skipped.length === 0, JSON.stringify(back));
        await look(back.agents[0]?.id ?? "", server);
        return [away, back];
      } finally {
        for (const [agentId, place] of made) await api.agent.deleteAgent(agentId, place);
      }
    },
  ],
  [
    "computer: its connections",
    async (api, server) => [
      await api.githubConnector.hostStatus(server),
      await api.githubConnector.hostRepositories(server),
      await api.messaging.hostGetWhatsAppOverview(server),
      await api.messaging.hostGetWhatsAppLinkState(server),
      await api.bitwardenConnector.hostStatus(server),
      await api.onePasswordConnector.hostStatus(server),
      await api.passwordManagers.hostList(server),
    ],
  ],
];
