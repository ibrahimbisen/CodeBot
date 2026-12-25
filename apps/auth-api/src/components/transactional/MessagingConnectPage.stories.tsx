import { translateFor } from "@codebot/i18n";
import type { JSX } from "@solidjs/web";
import { createRootRoute, createRoute, createRouter, RouterContextProvider } from "@tanstack/solid-router";
import type { Meta, StoryObj } from "storybook-solidjs-vite";
import { siteText } from "../../lib/site-text";
import "../../styles.css";
import { SiteTextProvider } from "../landing/SiteText";
import { MessagingConnectView } from "./MessagingConnectPage";
import { messagingConnectText } from "./page-text";

const rootRoute = createRootRoute();
rootRoute.addChildren([
  createRoute({ getParentRoute: () => rootRoute, path: "/" }),
  createRoute({ getParentRoute: () => rootRoute, path: "/news" }),
  createRoute({ getParentRoute: () => rootRoute, path: "/guides" }),
  createRoute({ getParentRoute: () => rootRoute, path: "/marketplace" }),
  createRoute({ getParentRoute: () => rootRoute, path: "/marketplace/apps" }),
  createRoute({ getParentRoute: () => rootRoute, path: "/download" }),
]);
const router = createRouter({ routeTree: rootRoute });

function WithRouter(props: { children: () => JSX.Element }) {
  return (
    <RouterContextProvider router={router}>
      {() => (
        <SiteTextProvider chrome={{ lang: "en", dir: "ltr", text: siteText(translateFor("en")) }}>
          {props.children()}
        </SiteTextProvider>
      )}
    </RouterContextProvider>
  );
}

const SLACK_TEXT = messagingConnectText(translateFor("en"), "slack");
const DISCORD_TEXT = messagingConnectText(translateFor("en"), "discord");

const meta = {
  title: "Site/Messaging connect page",
  component: MessagingConnectView,
  args: { provider: "slack", lang: "en", text: SLACK_TEXT, openUrl: "", failure: null },
  parameters: { layout: "fullscreen", a11y: { test: "error" } },
  render: (args) => <WithRouter>{() => <MessagingConnectView {...args} />}</WithRouter>,
} satisfies Meta<typeof MessagingConnectView>;

export default meta;
type Story = StoryObj<typeof meta>;

export const SlackReturnToCodeBot: Story = {
  args: { openUrl: "codebot://slack-workspace?nonce=example&grant=example" },
};

export const SlackInBrowserClient: Story = {
  args: { webClient: true },
};

export const SlackWorkspaceTaken: Story = {
  args: { failure: "slack_workspace_taken" },
};

export const SlackCancelled: Story = {
  args: { failure: "access_denied" },
};

export const SlackTabClosed: Story = {
  args: { failure: "slack_tab_closed" },
};

export const SlackUnknownError: Story = {
  args: { failure: "slack_something_new" },
};

export const DiscordReturnToCodeBot: Story = {
  args: { provider: "discord", text: DISCORD_TEXT, openUrl: "codebot://discord-guild?nonce=example&grant=example" },
};

export const DiscordGuildTaken: Story = {
  args: { provider: "discord", text: DISCORD_TEXT, failure: "discord_guild_taken" },
};

export const DiscordSignInExpired: Story = {
  args: { provider: "discord", text: DISCORD_TEXT, failure: "discord_state_invalid" },
};
