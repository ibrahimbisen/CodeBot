import { chatVisualItemType } from "@codebot/contracts/chat-visual";
import type { AttachmentPreviewKind, AttachmentSummary, ConversationMessage } from "@codebot/contracts/ipc";
import { isDynamicRecord, isString } from "@codebot/contracts/runtime-values";
import { Toaster } from "@codebot/ui";
import { PageFrameAddress } from "@codebot/ui/features/conversation/page-frame";
import { render } from "@solidjs/web";
import { WebWorkspace } from "../src/features/web-client/WebWorkspace";
import { createWebAppearancePreference } from "../src/features/web-client/web-appearance-preference";
import type { WebRuntimeFactory } from "../src/features/web-client/web-client-context";
import type { WebFile } from "../src/features/web-client/web-runtime";
import { WindowBackdropBubbles } from "../src/features/window/backdrop-bubbles";
import { StaticI18nProvider } from "../src/i18n-context";
import { mockAccountCatalogFetch } from "../src/preview/mock-account-catalog";
import { createMockCodeBot } from "../src/preview/mock-codebot";
import { mockWebRuntimeFor } from "../src/preview/mock-web-runtime";
import "../src/styles.css";
import "../src/features/web-client/web-client.css";

const VISUAL = "visual.html";
const CODE = [
  "```ts",
  "export function add(first: number, second: number): number {",
  "  return first + second;",
  "}",
  "```",
];

async function testFiles(): Promise<WebFile[]> {
  const answer = await (await fetch("./files.json")).json();
  if (!Array.isArray(answer)) throw new Error("The test gave no files.");
  return answer.map((file) => {
    if (!isDynamicRecord(file) || !isString(file.name) || !isString(file.mimeType) || !isString(file.base64))
      throw new Error("A file of the test is not valid.");
    return { name: file.name, mimeType: file.mimeType, base64: file.base64 };
  });
}

function previewKindOf(mimeType: string): AttachmentPreviewKind {
  if (mimeType.startsWith("image/")) return "image";
  if (mimeType === "application/pdf") return "pdf";
  return mimeType.startsWith("text/") ? "text" : "none";
}

function summary({ name, mimeType, base64 }: WebFile): AttachmentSummary {
  const previewKind = previewKindOf(mimeType);
  const size = atob(base64).length;
  return {
    id: name,
    name,
    size,
    kind: previewKind === "image" ? "image" : "file",
    mimeType,
    previewKind,
    previewUrl: null,
  };
}

function runtimeWith(files: readonly WebFile[]): WebRuntimeFactory {
  return (_accountId, events) => {
    const mock = createMockCodeBot({ advancedFeatures: { routines: true, channels: true, marketplace: true } });
    const base = mockWebRuntimeFor(mock, events);
    const file = async (id: string) => {
      const found = files.find((entry) => entry.name === id);
      if (!found) throw new Error(`No file ${id}.`);
      return found;
    };
    const message = (id: string, extra: Partial<ConversationMessage>): ConversationMessage => ({
      id,
      author: "assistant",
      source: "assistant",
      text: "",
      createdAt: new Date().toISOString(),
      status: "completed",
      ...extra,
    });
    return {
      ...base,
      download: file,
      downloadPreview: file,
      connect: async (...args) => {
        const [agent] = await mock.api.agent.listAgents();
        if (!agent) throw new Error("The mock host needs an agent.");
        const shown = files.map(summary);
        mock.updateConversationSnapshot(agent.id, (snapshot) => {
          snapshot.activeTurnId = null;
          snapshot.messages = [
            message("rule-files", {
              author: "user",
              source: "user",
              text: "Look at these files",
              attachments: shown.filter((entry) => entry.name !== VISUAL),
            }),
            message("rule-code", { text: CODE.join("\n") }),
            message("rule-visual", {
              text: "Page of an agent",
              itemType: chatVisualItemType(200),
              attachments: shown.filter((entry) => entry.name === VISUAL),
            }),
          ];
        });
        return base.connect(...args);
      },
    };
  };
}

function RulePage(props: { files: readonly WebFile[]; frame: string | null }) {
  const preference = createWebAppearancePreference();
  return (
    <StaticI18nProvider locale="en">
      <PageFrameAddress value={props.frame}>
        <WindowBackdropBubbles>
          <div class="web-app">
            <Toaster />
            <WebWorkspace
              accountId="preview-account"
              accountEmail="you@example.com"
              accountName="Preview User"
              appearance={preference.appearance()}
              onChangeAppearance={preference.setAppearance}
              accountFetch={mockAccountCatalogFetch()}
              onSessionCheck={async () => {}}
              onLogout={async () => {}}
              createRuntime={runtimeWith(props.files)}
            />
          </div>
        </WindowBackdropBubbles>
      </PageFrameAddress>
    </StaticI18nProvider>
  );
}

const root = document.getElementById("root");
if (!root) throw new Error("The page has no root.");
const files = await testFiles();
const frame = new URL(window.location.href).searchParams.has("without-frame-page") ? null : "/app-frame";
render(() => <RulePage files={files} frame={frame} />, root);
