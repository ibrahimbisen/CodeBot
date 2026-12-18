import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { App } from "../src/App";
import type { ContactsAccess, LocalContact, LocalPeopleApi } from "../src/features/people/local-people";
import { CodeBotPlayground } from "../src/preview/CodeBotPlayground";
import { createMockCodeBot } from "../src/preview/mock-codebot";
import { STORY_PRESENCE } from "./fixtures";
import { groupChatSeeds } from "./group-chat-fixtures";

declare global {
  interface Window {
    sharedLinks?: unknown[];
  }
}

const meta = {
  title: "Channels/Add people to a group chat",
  component: App,
  parameters: { layout: "fullscreen" },
} satisfies Meta<typeof App>;

export default meta;
type Story = StoryObj<typeof meta>;

const FAKE_CONTACTS: Array<{ name: string; emails: string[]; photo: string | null }> = [
  {
    name: "Mehmet Yilmaz",
    emails: ["mehmet@example.com", "mehmet.yilmaz@example.org"],
    photo:
      "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 80 80'%3E%3Crect width='80' height='80' fill='%238fb9c9'/%3E%3Ccircle cx='40' cy='32' r='14' fill='%23fbe3a1'/%3E%3Cpath d='M12 80c4-22 52-22 56 0z' fill='%23355c4b'/%3E%3C/svg%3E",
  },
  { name: "Meryem Kaya", emails: ["meryem@example.com"], photo: null },
];

function fakeLocalPeople(start: Exclude<ContactsAccess, "unavailable">, answer: "allowed" | "denied"): LocalPeopleApi {
  let access = start;
  return {
    contactsAccess: async () => access,
    askContacts: async () => {
      access = answer;
      return access;
    },
    findContacts: async (query): Promise<LocalContact[]> => {
      const typed = query.trim().toLowerCase();
      if (access !== "allowed" || !typed) return [];
      return FAKE_CONTACTS.flatMap((contact) =>
        contact.emails
          .filter((email) => contact.name.toLowerCase().includes(typed) || email.includes(typed))
          .map((email) => ({ name: contact.name, email, photo: contact.photo })),
      );
    },
    shareLink: async (request) => {
      window.sharedLinks = [...(window.sharedLinks ?? []), request];
    },
  };
}

const ONLY_ME = {
  ...STORY_PRESENCE,
  members: STORY_PRESENCE.members.filter((member) => member.id === "member-self").slice(0, 1),
};

function seeds() {
  return groupChatSeeds().map((seed) =>
    seed.channel.id === "group-empty"
      ? {
          ...seed,
          channel: {
            ...seed.channel,
            name: "Hexis Group Chat Gang",
            members: [{ agentId: "research" }, { agentId: "sales" }],
            leadAgentId: "research",
            people: [{ memberId: "member-self", since: "start" as const }],
          },
        }
      : seed,
  );
}

function Playground(props: { access?: Exclude<ContactsAccess, "unavailable">; answer?: "allowed" | "denied" }) {
  if (props.access) window.codebotLocalPeople = fakeLocalPeople(props.access, props.answer ?? "allowed");
  else delete window.codebotLocalPeople;
  return (
    <CodeBotPlayground
      options={{
        channels: seeds(),
        advancedFeatures: { channels: true },
        presence: ONLY_ME,
        teamMembers: ONLY_ME.members,
      }}
      dependencies={{ createMock: createMockCodeBot, renderApp: () => <App /> }}
    />
  );
}

export const ContactsNotAsked: Story = { render: () => <Playground access="unknown" /> };
export const ContactsAllowed: Story = { render: () => <Playground access="allowed" /> };
export const ContactsRefused: Story = { render: () => <Playground access="unknown" answer="denied" /> };
export const WithoutContacts: Story = { render: () => <Playground /> };
