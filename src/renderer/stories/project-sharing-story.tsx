import type { TeamMemberSummary, TeamPresenceMember } from "@codebot/contracts/ipc";
import { translateFor } from "@codebot/i18n";
import { screen, userEvent, within } from "storybook/test";
import { STORY_PRESENCE, STORY_SERVERS } from "../src/preview/fixtures";
import type { MockCodeBotControls, MockCodeBotOptions } from "../src/preview/mock-codebot";
import type { MockProjectSeed, MockSharingSeed } from "../src/preview/mock-projects";
import { PrototypeApp } from "./prototype-support";

const baseMember = STORY_PRESENCE.members[2];
if (!baseMember) throw new Error("The story presence has no third member");
const BASE_MEMBER: TeamPresenceMember = baseMember;

function person(id: string, name: string, role: TeamPresenceMember["role"] = "member"): TeamPresenceMember {
  return {
    ...BASE_MEMBER,
    id,
    username: name.split(" ")[0]?.toLowerCase() ?? id,
    email: `${id}@example.com`,
    name,
    role,
    online: false,
  };
}

export const SHARE_PEOPLE: TeamPresenceMember[] = [
  ...STORY_PRESENCE.members,
  person("member-ben", "Ben Carter"),
  person("member-anna", "Anna Lee"),
  person("member-cy", "Cy Ng"),
];

export function manyPeople(count: number, longNames = false): TeamPresenceMember[] {
  return [
    ...STORY_PRESENCE.members,
    ...Array.from({ length: count }, (_, index) =>
      person(
        `member-bulk-${index}`,
        longNames
          ? `Alexandra-Bartholomew Montgomery-Featherstonehaugh the ${index + 1}th of Wolverhampton`
          : `Person ${String(index + 1).padStart(3, "0")}`,
      ),
    ),
  ];
}

const TITLES = [
  "Fix the cart badge count",
  "Add the order export endpoint",
  "Tax notes for the 2026 invoices",
  "Deploy plan for Friday",
  "Why does the login redirect loop?",
  "Rename the checkout components",
  "Write release notes",
  "Review the pull request from Ben",
];

function chats(agentIds: string[], perAgent = TITLES.length, long = false): NonNullable<MockProjectSeed["chats"]> {
  return agentIds.flatMap((agentId, agentIndex) =>
    Array.from({ length: perAgent }, (_, index) => ({
      agentId,
      title: long
        ? `A very long chat title that keeps going to test how the row clips its text number ${index + 1}`
        : (TITLES[(index + agentIndex) % TITLES.length] ?? `Task ${index + 1}`),
      minutesAgo: 20 + index * 700 + agentIndex * 37,
      archived: index === perAgent - 1 && perAgent > 4,
      messages: [{ author: "user" as const, text: "Hello" }],
    })),
  );
}

export const SHARE_AGENTS = [
  { id: "share-ada", name: "Ada", role: "Frontend" },
  { id: "share-linus", name: "Linus", role: "Backend" },
  { id: "share-grace", name: "Grace", role: "Reviewer" },
];

export function ownerProject(sharing: MockSharingSeed, overrides: Partial<MockProjectSeed> = {}): MockProjectSeed {
  return {
    id: "share-shop",
    name: "Web shop",
    color: "#3b82f6",
    mainFolder: "/Users/demo/Projects/web-shop",
    accessLevel: "normal",
    agents: SHARE_AGENTS,
    chats: chats(SHARE_AGENTS.map((agent) => agent.id)),
    sharing,
    ...overrides,
  };
}

export const SHARED_LIST: MockSharingSeed = {
  members: [
    { memberId: "member-ben", level: "view", chats: { all: false, main: ["share-ada"], tasks: [] } },
    { memberId: "member-anna", level: "chat", chats: { all: true } },
  ],
  exposure: { otherAccess: [{ memberId: "member-jon", agents: 2, highest: "chat" }] },
};

export function sharedProject(sharing: MockSharingSeed, overrides: Partial<MockProjectSeed> = {}): MockProjectSeed {
  return { ...ownerProject(sharing), id: "share-docs", name: "Docs site", ...overrides };
}

export { chats as storyChats };

const english = translateFor("en");

export type StoryStep =
  | "settings"
  | "people"
  | "add"
  | "pick"
  | "pickSecond"
  | "remove"
  | "tickOne"
  | "levelFirst"
  | "levelSecond"
  | "save"
  | "leave"
  | "openAda"
  | "revoke";

let revokeMainChat: (() => void) | undefined;

/** Lets a story take the main chat away from the member while it is open (S-12). */
export function revokeMainChatOnDemand(mock: MockCodeBotControls): void {
  let revoked = false;
  let fire: ((event: { serverId: string; projectId: string }) => void) | undefined;
  const projects = mock.api.projects;
  const get = projects.get.bind(projects);
  const onSharingChanged = projects.onSharingChanged.bind(projects);
  projects.get = async (...args) => {
    const detail = await get(...args);
    return revoked
      ? { ...detail, agents: detail.agents.map((agent) => ({ ...agent, mainChatShared: false })) }
      : detail;
  };
  projects.onSharingChanged = (listener) => {
    fire = listener;
    return onSharingChanged(listener);
  };
  revokeMainChat = () => {
    revoked = true;
    for (const project of ["share-shop"]) fire?.({ serverId: "local", projectId: project });
  };
}

export function sharingPlay(projectName: string, steps: readonly StoryStep[]) {
  return async ({ canvasElement }: { canvasElement: HTMLElement }): Promise<void> => {
    const canvas = within(canvasElement);
    const timeout = { timeout: 20_000 };
    for (const step of steps) {
      if (step === "settings") {
        const [header] = await canvas.findAllByText(projectName, undefined, timeout);
        if (!header) throw new Error("Project section not found");
        await userEvent.pointer({ keys: "[MouseRight]", target: header });
        await userEvent.click(await screen.findByRole("menuitem", { name: english("project.settings.title") }));
      } else if (step === "leave") {
        const [header] = await canvas.findAllByText(projectName, undefined, timeout);
        if (!header) throw new Error("Project section not found");
        await userEvent.pointer({ keys: "[MouseRight]", target: header });
        await userEvent.click(await screen.findByRole("menuitem", { name: english("project.sharing.leave.action") }));
      } else if (step === "people") {
        await userEvent.click(await screen.findByRole("tab", { name: english("project.sharing.tab") }, timeout));
      } else if (step === "add") {
        await userEvent.click(await screen.findByRole("button", { name: english("project.sharing.add") }, timeout));
      } else if (step === "pick" || step === "pickSecond") {
        const buttons = await screen.findAllByRole("button", { name: english("project.sharing.changeChats") }, timeout);
        const target = buttons[step === "pick" ? 0 : 1];
        if (!target) throw new Error("Change chats button not found");
        await userEvent.click(target);
      } else if (step === "remove") {
        const [button] = await screen.findAllByRole("button", { name: /^Remove / }, timeout);
        if (!button) throw new Error("Remove button not found");
        await userEvent.click(button);
      } else if (step === "tickOne") {
        const rows = await screen.findAllByRole("treeitem", undefined, timeout);
        const row = rows.find((element) => element.getAttribute("data-kind") === "chat");
        if (!row) throw new Error("Chat row not found");
        await userEvent.click(row);
      } else if (step === "levelFirst" || step === "levelSecond") {
        const selects = await screen.findAllByRole("combobox", undefined, timeout);
        const target = selects[step === "levelFirst" ? 1 : 2];
        if (!target) throw new Error("Level select not found");
        await userEvent.selectOptions(
          target,
          target instanceof HTMLSelectElement && target.value === "chat" ? "view" : "chat",
        );
      } else if (step === "openAda") {
        await new Promise((resolve) => setTimeout(resolve, 3000));
        const rows = await canvas.findAllByRole("button", { name: /^Ada\b/ }, timeout);
        const row = rows[0];
        if (!row) throw new Error("Agent row not found");
        await userEvent.click(row);
      } else if (step === "revoke") {
        await new Promise((resolve) => setTimeout(resolve, 600));
        revokeMainChat?.();
      } else if (step === "save") {
        await userEvent.click(await screen.findByRole("button", { name: english("project.sharing.save") }, timeout));
      }
    }
  };
}

export function SharingStory(props: {
  projects: MockProjectSeed[];
  people?: TeamPresenceMember[];
  members?: "loading" | "error";
  options?: MockCodeBotOptions;
  setup?: (mock: MockCodeBotControls) => void;
}) {
  const people = props.people ?? SHARE_PEOPLE;
  const teamMembers: TeamMemberSummary[] = people.map(({ online: _online, typingAgentId: _typing, ...rest }) => rest);
  return (
    <PrototypeApp
      options={{
        projects: props.projects,
        presence: { ...STORY_PRESENCE, members: people },
        teamMembers,
        ...props.options,
      }}
      setup={(mock) => {
        if (props.members === "loading")
          mock.api.servers.listMembers = () => new Promise<TeamMemberSummary[]>(() => undefined);
        if (props.members === "error")
          mock.api.servers.listMembers = () => Promise.reject(new Error("The connection was lost."));
        props.setup?.(mock);
      }}
    />
  );
}

export function offlineServers(): NonNullable<MockCodeBotOptions["servers"]> {
  return STORY_SERVERS.map((server) => (server.kind === "local" ? { ...server, state: "offline" as const } : server));
}

/** The active server is a joined server whose host has projects but not `project-sharing-v1`. */
export function oldServers(): NonNullable<MockCodeBotOptions["servers"]> {
  return STORY_SERVERS.map((server) =>
    server.kind === "local"
      ? {
          ...server,
          kind: "remote" as const,
          role: "owner" as const,
          compatibility: {
            localAppVersion: "0.80.400",
            hostAppVersion: "0.80.300",
            localProtocol: { minimum: 3, maximum: 10 },
            hostProtocol: { minimum: 3, maximum: 9 },
            negotiatedProtocol: 9,
            capabilities: ["projects-v1"],
          },
        }
      : server,
  );
}
