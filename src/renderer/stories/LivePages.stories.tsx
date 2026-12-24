import type { CloudSyncState } from "@codebot/contracts/ipc";
import { createSignal, createStore } from "solid-js";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { LivePagesList } from "../src/features/live-pages/LivePagesList";
import { createLivePageFolders } from "../src/features/live-pages/live-page-folders";
import { createLivePagesController } from "../src/features/live-pages/live-pages-controller";
import type { LivePageQuery } from "../src/features/live-pages/live-pages-view";
import { PlatformProvider } from "../src/platform";
import { CodeBotPlayground } from "../src/preview/CodeBotPlayground";
import { createMockLivePages, type MockLivePagesOptions } from "../src/preview/mock-live-pages";
import { STORY_APP_INFO } from "./fixtures";

const ignore = () => undefined;

function LivePagesStory(props: { seed?: MockLivePagesOptions; account?: CloudSyncState }) {
  const [query, setQuery] = createStore<LivePageQuery>({ search: "", filter: "all", sort: "newest", folder: null });
  const [activePath, setActivePath] = createSignal<string | null>(null);
  const state = props.account ?? "signed-in";
  const livePages = createMockLivePages(props.seed);
  const pages = createLivePagesController(
    {
      livePages,
      cloudSync: {
        status: async () => ({ state, serverUrl: "https://cloud.example.com", account: "alex", error: null }),
        onChanged: () => ignore,
      },
    },
    ignore,
  );
  const folders = createLivePageFolders(pages.accountKey, livePages, ignore);
  return (
    <PlatformProvider appInfo={STORY_APP_INFO}>
      <div style={{ height: "100vh" }}>
        <LivePagesList
          pages={pages}
          folders={folders}
          query={query}
          onQueryChange={(change) =>
            setQuery((draft) => {
              Object.assign(draft, change);
            })
          }
          activePath={activePath()}
          onActivePathChange={setActivePath}
          onOpen={ignore}
          onOpenWindow={ignore}
          onSignIn={ignore}
          onClose={ignore}
        />
      </div>
    </PlatformProvider>
  );
}

const meta = {
  title: "Live Pages/List",
  parameters: { layout: "fullscreen" },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = { render: () => <LivePagesStory /> };
export const ManyPages: Story = { render: () => <LivePagesStory seed={{ count: 2000 }} /> };
export const OnePage: Story = { render: () => <LivePagesStory seed={{ count: 1 }} /> };
export const TwoPages: Story = { render: () => <LivePagesStory seed={{ count: 2 }} /> };
export const InAppTwoPages: Story = {
  render: () => <CodeBotPlayground options={{ livePages: { count: 2 } }} />,
};
export const InAppManyPages: Story = { render: () => <CodeBotPlayground /> };
export const LongNames: Story = { render: () => <LivePagesStory seed={{ longNames: true }} /> };
export const LoadingList: Story = { render: () => <LivePagesStory seed={{ listing: "loading" }} /> };
export const FailedList: Story = { render: () => <LivePagesStory seed={{ listing: "failed" }} /> };
export const LoadingPreviews: Story = { render: () => <LivePagesStory seed={{ previews: "loading" }} /> };
export const NoPreviews: Story = { render: () => <LivePagesStory seed={{ previews: "none" }} /> };
export const OfflinePreviews: Story = { render: () => <LivePagesStory seed={{ previews: "offline" }} /> };
export const FailedPreviews: Story = { render: () => <LivePagesStory seed={{ previews: "failed" }} /> };
export const MissingPages: Story = { render: () => <LivePagesStory seed={{ previews: "missing" }} /> };
export const SignedOutPreviews: Story = { render: () => <LivePagesStory seed={{ previews: "signed-out" }} /> };
export const Incomplete: Story = { render: () => <LivePagesStory seed={{ complete: false }} /> };
export const Empty: Story = { render: () => <LivePagesStory seed={{ count: 0 }} /> };
export const SignedOut: Story = { render: () => <LivePagesStory account="signed-out" /> };
export const Expired: Story = { render: () => <LivePagesStory account="expired" /> };
