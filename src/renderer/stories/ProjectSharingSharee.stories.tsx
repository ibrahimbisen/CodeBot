import type { Meta, StoryObj } from "storybook-solidjs-vite";
import type { MockProjectSeed } from "../src/preview/mock-projects";
import { ownerProject, SharingStory, type StoryStep, sharingPlay } from "./project-sharing-story";

const meta = {
  title: "Projects/Sharing/Member",
  parameters: { layout: "fullscreen" },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

type Viewer = NonNullable<NonNullable<MockProjectSeed["sharing"]>["viewer"]>;

const viewer = (value: Partial<Viewer>): Viewer => ({
  myLevel: "chat",
  shared: true,
  chats: "all",
  ownerName: "Anna",
  ...value,
});

const project = (name: string, id: string, value: Partial<Viewer>): MockProjectSeed => ({
  ...ownerProject({ viewer: viewer(value) }),
  id,
  name,
});

function story(name: string, projects: MockProjectSeed[], steps: StoryStep[] = []): Story {
  return {
    render: () => <SharingStory projects={projects} />,
    play: sharingPlay(name, steps),
  };
}

export const Marks = story("Shared by Anna", [
  project("Chat access", "m-chat", {}),
  project("View only", "m-view", { myLevel: "view" }),
  project("Some chats", "m-picked", { chats: "picked" }),
  project("From the host", "m-host", { ownerName: null }),
]);

export const LeaveProject = story(
  "Chat access",
  [project("Chat access", "m-chat", {}), project("View only", "m-view", { myLevel: "view" })],
  ["leave"],
);

export const ManageMember = story(
  "Chat access",
  [project("Chat access", "m-manage", { myLevel: "manage" })],
  ["settings"],
);
