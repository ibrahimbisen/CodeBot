import type { AgentTemplateDetail } from "@codebot/contracts/ipc";
import { createFileRoute, notFound } from "@tanstack/solid-router";
import { AgentTemplateNotSharedPage } from "../../components/agents/AgentTemplateNotSharedPage";
import { AgentTemplatePage } from "../../components/agents/AgentTemplatePage";
import { agentTemplatePath } from "../../lib/agent-template-path";
import { readAgentTemplate } from "../../lib/agent-templates";
import { CODEBOT_SOCIAL_IMAGE_ALT, CODEBOT_SOCIAL_IMAGE_URL } from "../../lib/site-metadata";

async function loadAgentTemplate(templateId: string): Promise<AgentTemplateDetail> {
  const template = await readAgentTemplate({ data: templateId });
  if (!template) throw notFound();
  return template;
}

async function agentTemplateHead(template: AgentTemplateDetail, siteUrl: string) {
  const { AGENT_TEMPLATE_CARD } = await import("@codebot/contracts/ipc");
  const { markdownPreviewText } = await import("@codebot/contracts/markdown-preview-text");
  const url = new URL(agentTemplatePath(template.id), siteUrl).toString();
  const title = `${template.name} — CodeBot agent`;
  const description = template.title || markdownPreviewText(template.description).slice(0, 200);
  const card = template.cardUrl
    ? {
        url: new URL(template.cardUrl, siteUrl).toString(),
        alt: `${template.name}, a CodeBot agent by ${template.creatorName}`,
      }
    : { url: CODEBOT_SOCIAL_IMAGE_URL, alt: CODEBOT_SOCIAL_IMAGE_ALT };
  return {
    meta: [
      { title },
      { name: "description", content: description },
      { name: "robots", content: "noindex, nofollow" },
      { property: "og:type", content: "website" },
      { property: "og:site_name", content: "CodeBot" },
      { property: "og:url", content: url },
      { property: "og:title", content: title },
      { property: "og:description", content: description },
      { property: "og:image", content: card.url },
      { property: "og:image:alt", content: card.alt },
      ...(template.cardUrl
        ? [
            { property: "og:image:type", content: "image/png" },
            { property: "og:image:width", content: String(AGENT_TEMPLATE_CARD.width) },
            { property: "og:image:height", content: String(AGENT_TEMPLATE_CARD.height) },
          ]
        : []),
      { name: "twitter:card", content: "summary_large_image" },
      { name: "twitter:title", content: title },
      { name: "twitter:description", content: description },
      { name: "twitter:image", content: card.url },
      { name: "twitter:image:alt", content: card.alt },
    ],
    links: [{ rel: "canonical", href: url }],
  };
}

const NOT_SHARED_HEAD = {
  meta: [{ title: "Agent no longer shared — CodeBot" }, { name: "robots", content: "noindex, nofollow" }],
};

export const Route = createFileRoute("/agents/$templateId")({
  loader: ({ params }) => loadAgentTemplate(params.templateId),
  head: ({ loaderData, match }) => {
    if (loaderData) return agentTemplateHead(loaderData, match.context.siteUrl);
    return match.status === "notFound" ? NOT_SHARED_HEAD : {};
  },
  headers: () => ({ "X-Robots-Tag": "noindex, nofollow", "Cache-Control": "private, no-store" }),
  component: AgentTemplateRoute,
  notFoundComponent: AgentTemplateNotSharedPage,
});

function AgentTemplateRoute() {
  const template = Route.useLoaderData();
  return <AgentTemplatePage template={template()} />;
}
