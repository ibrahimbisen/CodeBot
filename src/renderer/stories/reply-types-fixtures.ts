import type { AgentEvent, AttachmentSummary, ConversationMessage } from "@codebot/contracts/ipc";
import { type ConversationUiBlock, uiBlockFallbackQuestions } from "@codebot/contracts/ui-blocks";
import type { AgentMessage } from "@codebot/ui/data";
import { toAgentMessages } from "../src/app-message-projection";

export const REPLY_TYPES_AGENT_ID = "chief";

const imageUrl = new URL("../src/assets/codebot-logo-production.png", import.meta.url).href;
const screenshotUrl = new URL("./assets/remote-desktop-mac-mock.png", import.meta.url).href;
const svgUrl = new URL("./assets/browser-takeover-preview.svg", import.meta.url).href;

const RED_DOT_PNG =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAoAAAAKCAYAAACNMs+9AAAAFUlEQVR42mP8z8BQz0AEYBxVSF+FAP5FDvcfRYWgAAAAAElFTkSuQmCC";
const SVG_DATA_URL = `data:image/svg+xml;utf8,${encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" width="120" height="40"><rect width="120" height="40" rx="8" fill="#4f7cff"/><text x="60" y="26" font-size="16" text-anchor="middle" fill="white">SVG</text></svg>',
)}`;

let clock = Date.parse("2026-12-12T09:00:00.000Z");
function at(): string {
  clock += 30_000;
  return new Date(clock).toISOString();
}

function user(id: string, text: string): ConversationMessage {
  return { id, author: "user", text, createdAt: at(), status: "completed" };
}

function reply(id: string, text: string, extra: Partial<ConversationMessage> = {}): ConversationMessage {
  return { id, author: "assistant", text, createdAt: at(), status: "completed", ...extra };
}

const LONG_CODE = Array.from(
  { length: 120 },
  (_, index) => `export const value${index} = compute(${index}, "a fairly long argument string ${index}");`,
).join("\n");

const LONG_WORD = `Supercalifragilisticexpialidocious${"x".repeat(220)}End`;
const LONG_URL = `https://example.com/a/very/long/path/${"segment/".repeat(30)}end?query=${"q".repeat(80)}`;

export const STATIC_HTML_PAGE = [
  '<main style="font-family:system-ui;display:grid;gap:10px;padding:8px">',
  '  <h2 style="margin:0;color:#4f7cff">Static page</h2>',
  '  <p style="margin:0">Inline CSS, an inline SVG and a data: image.</p>',
  '  <svg width="160" height="40" viewBox="0 0 160 40"><rect width="160" height="40" rx="6" fill="#2fb37a"/><text x="80" y="26" text-anchor="middle" fill="#fff" font-size="16">inline svg</text></svg>',
  `  <img alt="dot" width="20" height="20" src="${RED_DOT_PNG}">`,
  '  <a href="https://example.com/docs">External link</a>',
  "</main>",
].join("\n");

export const SCRIPT_HTML_PAGE = [
  '<div id="out" style="font-family:system-ui">Script must not run: this text stays.</div>',
  "<script>document.getElementById('out').textContent = 'SCRIPT RAN'; window.parent.postMessage('script-ran', '*');</script>",
  '<img src="x" onerror="document.body.dataset.inlineHandlerRan = 1">',
].join("\n");

export const LIVE_PAGE_HTML = [
  "<!doctype html><html><body style='font-family:system-ui;margin:0;padding:12px'>",
  "<h3 style='margin:0 0 8px'>Live page</h3>",
  "<p id='p'>Rendered by html_render.</p>",
  "<script>document.getElementById('p').textContent = 'Live page script ran (allowed in the visual frame).';</script>",
  "</body></html>",
].join("");

const imageAttachment: AttachmentSummary = {
  id: "reply-types-image",
  name: "chart.png",
  size: 48_213,
  kind: "image",
  mimeType: "image/png",
  previewKind: "image",
  previewUrl: imageUrl,
};
const pdfAttachment: AttachmentSummary = {
  id: "reply-types-pdf",
  name: "report.pdf",
  size: 842_752,
  kind: "file",
  mimeType: "application/pdf",
  previewKind: "pdf",
  previewUrl: null,
};
const textAttachment: AttachmentSummary = {
  id: "reply-types-text",
  name: "notes.txt",
  size: 1_024,
  kind: "file",
  mimeType: "text/plain",
  previewKind: "text",
  previewUrl: null,
};
const zipAttachment: AttachmentSummary = {
  id: "reply-types-zip",
  name: "build-output.zip",
  size: 12_582_912,
  kind: "file",
  mimeType: "application/zip",
  previewKind: "none",
  previewUrl: null,
};
const missingImageAttachment: AttachmentSummary = {
  id: "reply-types-missing",
  name: "deleted-screenshot.png",
  size: 0,
  kind: "image",
  mimeType: "image/png",
  previewKind: "image",
  previewUrl: "/__codebot/missing/deleted-screenshot.png",
};
const livePageAttachment: AttachmentSummary = {
  id: "reply-types-live-page",
  name: "dashboard.html",
  size: LIVE_PAGE_HTML.length,
  kind: "file",
  mimeType: "text/html",
  previewKind: "text",
  previewUrl: null,
};

export const REPLY_TYPES_ATTACHMENTS = [
  imageAttachment,
  pdfAttachment,
  textAttachment,
  zipAttachment,
  missingImageAttachment,
  livePageAttachment,
];

const answeredConfirm: ConversationUiBlock = {
  version: 1,
  blockId: "reply-types-confirm-answered",
  spec: {
    type: "confirm",
    title: "Delete the old build folder?",
    danger: true,
    fields: [{ label: "Folder", value: "/Users/test/project/build" }],
    preview: "This removes **1.2 GB**.",
    actions: [
      { id: "delete", label: "Delete", style: "danger" },
      { id: "keep", label: "Keep", style: "ghost" },
    ],
  },
  state: { status: "answered", response: { actionId: "keep" }, outcome: "Keep" },
};

const expiredChoice: ConversationUiBlock = {
  version: 1,
  blockId: "reply-types-choice-expired",
  spec: {
    type: "choice",
    title: "Which branch?",
    options: [
      { id: "main", label: "main" },
      { id: "dev", label: "dev", meta: "3 ahead" },
    ],
  },
  state: { status: "expired" },
};

const questionsAnswered = {
  requestId: "reply-types-questions-answered",
  questions: [
    {
      id: "framework",
      header: "Framework",
      question: "Which test framework?",
      isSecret: false,
      options: [
        { label: "Vitest", description: "Fast" },
        { label: "Jest", description: "" },
      ],
    },
  ],
  resolution: {
    status: "answered" as const,
    responses: { framework: { status: "answered" as const, answers: ["Vitest"] } },
  },
};

function markdownBody(): string {
  return [
    "# Heading 1",
    "## Heading 2",
    "### Heading 3",
    "#### Heading 4",
    "",
    "Plain text with **bold**, *italic*, ***both***, ~~strike~~ and `inline code`.",
    "",
    "- Item one",
    "- Item two",
    "  - Nested item",
    "    - Deeper nested item",
    "1. First",
    "2. Second",
    "   1. Nested ordered",
    "",
    "- [x] Done task",
    "- [ ] Open task",
    "",
    "> A blockquote with **bold** text.",
    "> > A nested blockquote.",
    "",
    "---",
    "",
    "Emoji: 🚀 ✅ 👍🏽 👨‍👩‍👧‍👦 🇵🇱",
  ].join("\n");
}

function linksBody(): string {
  return [
    "Links: [CodeBot docs](https://example.com/docs), <https://example.com/autolink>, https://example.com/bare.",
    "",
    "File link: [main.rs](</Users/test/project/src/main.rs>) and [folder](</Users/test/project/src/>).",
    "",
    "Path with spaces: [My Notes.md](</Users/test/My Folder/My Notes.md>).",
    "",
    "Bare path: /Users/test/project/README.md and in code `/Users/test/project/Cargo.toml`.",
    "",
    "Relative path in code: `src/lib.rs`; file URL: [config](file:///Users/test/project/config.json).",
    "",
    "Unsafe link: [click](javascript:alert(1)).",
  ].join("\n");
}

function codeBody(): string {
  return [
    "```ts",
    "export function greet(name: string): string {",
    '  return "Hello, " + name;',
    "}",
    "```",
    "",
    "```rust",
    'fn main() { println!("hello"); }',
    "```",
    "",
    "```python",
    "def f(x):\n    return x * 2",
    "```",
    "",
    "```bash",
    "cargo build --release && ./target/release/app",
    "```",
    "",
    "```json",
    '{ "key": [1, 2, 3], "nested": { "ok": true } }',
    "```",
    "",
    "```sql",
    "SELECT id, name FROM users WHERE active = 1;",
    "```",
    "",
    "```diff",
    "- old line\n+ new line",
    "```",
    "",
    "```yaml",
    "name: build\non: push",
    "```",
    "",
    "```css",
    ".a { color: red; }",
    "```",
    "",
    "```go",
    "package main\nfunc main() {}",
    "```",
    "",
    "```swift",
    'print("hi")',
    "```",
    "",
    "```unknownlang",
    "some text in an unknown language",
    "```",
    "",
    "```",
    "no language at all",
    "```",
  ].join("\n");
}

function tablesBody(): string {
  return [
    "| Name | Value | Note |",
    "| --- | ---: | :---: |",
    "| Alpha | 1 | ok |",
    "| Beta | 22 | **bold** |",
    "",
    "| Capability | Free | Pro | Team |",
    "| --- | --- | --- | --- |",
    "| Chat | ✓ | ✓ | ✓ |",
    "| Agents | — | ✓ | ✓ |",
    "| Teams | — | — | ✓ |",
    "",
    "| C1 | C2 | C3 | C4 | C5 | C6 | C7 | C8 | C9 | C10 | C11 | C12 |",
    "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    `| ${Array.from({ length: 12 }, (_, i) => `wide cell value number ${i + 1}`).join(" | ")} |`,
  ].join("\n");
}

function mermaidBody(): string {
  return [
    "```mermaid",
    "flowchart LR",
    "  A[Start] --> B{Check}",
    "  B -->|yes| C[Ship]",
    "  B -->|no| D[Fix]",
    "```",
    "",
    "```mermaid",
    "sequenceDiagram",
    "  participant U as User",
    "  participant A as Agent",
    "  U->>A: Ask",
    "  A-->>U: Answer",
    "```",
    "",
    "```mermaid",
    "gantt",
    "  title Release",
    "  dateFormat YYYY-MM-DD",
    "  section Build",
    "  Compile :a1, 2026-12-01, 3d",
    "  Test :after a1, 2d",
    "```",
    "",
    "```mermaid",
    "flowchart LR",
    "  A --> --> B",
    "```",
  ].join("\n");
}

function htmlBody(): string {
  return [
    "Static page:",
    "",
    "```html",
    STATIC_HTML_PAGE,
    "```",
    "",
    "Page with a script:",
    "",
    "```html",
    SCRIPT_HTML_PAGE,
    "```",
  ].join("\n");
}

function mathBody(): string {
  return [
    "Inline math $E = mc^2$ and $\\frac{a}{b}$.",
    "",
    "$$",
    "\\int_0^1 x^2\\,dx = \\frac{1}{3}",
    "$$",
    "",
    "```math",
    "\\sum_{i=1}^{n} i = \\frac{n(n+1)}{2}",
    "```",
    "",
    "Invalid math: $\\frac{1}{$ stays text.",
  ].join("\n");
}

function imagesBody(): string {
  return [
    `Markdown image: ![Logo](${imageUrl})`,
    "",
    `Screenshot: ![Screenshot](${screenshotUrl})`,
    "",
    `SVG file: ![Preview](${svgUrl})`,
    "",
    `Data URL PNG: ![dot](${RED_DOT_PNG})`,
    "",
    `Data URL SVG: ![svg](${SVG_DATA_URL})`,
    "",
    "Local file image: ![shot](/Users/test/project/screenshot.png)",
    "",
    "Broken image: ![missing](https://invalid.example.invalid/missing.png)",
  ].join("\n");
}

function edgeTextBody(): string {
  return [
    `Long word: ${LONG_WORD}`,
    "",
    `Long URL: ${LONG_URL}`,
    "",
    "RTL: مرحبا بالعالم، هذا نص عربي طويل للاختبار.",
    "",
    "עברית: שלום עולם",
    "",
    "Mixed: The file `main.rs` يحتوي على الدالة.",
    "",
    "CJK: 这是**中文**文本。日本語のテキスト。",
    "",
    "Raw HTML in markdown: <b>bold?</b> <script>alert(1)</script> <img src=x onerror=alert(1)>",
  ].join("\n");
}

const traceStart = "2026-12-12T09:20:00.000Z";

export const REPLY_TYPES_CONVERSATION: ConversationMessage[] = [
  user("rt-u-1", "Show me every reply type."),
  reply("rt-plain", "Plain text reply. Short and simple.", {
    reactions: [
      { emoji: "👍", actor: { kind: "user" } },
      { emoji: "🚀", actor: { kind: "user" } },
    ],
  }),
  reply("rt-markdown", markdownBody()),
  reply("rt-links", linksBody()),
  reply("rt-code", codeBody()),
  reply("rt-long-code", ["```ts", LONG_CODE, "```"].join("\n")),
  reply("rt-tables", tablesBody()),
  reply("rt-mermaid", mermaidBody()),
  reply("rt-html", htmlBody()),
  reply("rt-math", mathBody()),
  reply("rt-images", imagesBody()),
  reply("rt-edge", edgeTextBody()),
  reply("rt-empty", ""),
  reply("rt-whitespace", "   \n\n  "),
  user("rt-u-2", "Attach the files."),
  reply("rt-attachments", "Here are the files.", {
    attachments: [imageAttachment, pdfAttachment, textAttachment, zipAttachment, missingImageAttachment],
  }),
  reply("rt-attachment-only", "", { attachments: [zipAttachment] }),
  reply("rt-image-only", "", { attachments: [imageAttachment] }),
  reply("rt-missing-only", "", { attachments: [missingImageAttachment] }),
  reply("rt-live-page", "Dashboard", { itemType: "visual-reply:320", attachments: [livePageAttachment] }),
  reply("rt-setting", "", { itemType: "setting-link:appearance.theme", author: "system", source: "system" }),
  reply("rt-ui-answered", "", {
    turnId: "rt-turn-ui",
    itemType: "question_prompt",
    questionPrompt: {
      requestId: "reply-types-confirm-answered",
      questions: uiBlockFallbackQuestions(answeredConfirm.spec),
      resolution: { status: "answered", responses: {} },
    },
    uiBlock: answeredConfirm,
  }),
  reply("rt-ui-expired", "", {
    turnId: "rt-turn-ui-2",
    itemType: "question_prompt",
    questionPrompt: {
      requestId: "reply-types-choice-expired",
      questions: uiBlockFallbackQuestions(expiredChoice.spec),
      resolution: null,
    },
    uiBlock: expiredChoice,
  }),
  reply("rt-questions-answered", "", {
    turnId: "rt-turn-q",
    itemType: "question_prompt",
    questionPrompt: questionsAnswered,
  }),
  user("rt-u-3", "Run the tools."),
  reply("rt-commentary-1", "Reading the project files.", {
    turnId: "rt-turn-tools",
    itemType: "commentary",
    createdAt: traceStart,
  }),
  reply("rt-subagents", "", {
    turnId: "rt-turn-tools",
    itemType: "subagents",
    subagents: [
      {
        id: "sa-1",
        title: "Search the codebase",
        agentType: "Explore",
        prompt: "Find the renderer",
        status: "completed",
        startedAt: "2026-12-12T09:20:01.000Z",
        endedAt: "2026-12-12T09:20:09.000Z",
        steps: [
          { id: "s1", kind: "search", text: "grep MessageRendering" },
          { id: "s2", kind: "read", text: "MessageRendering.tsx" },
        ],
        error: null,
      },
      {
        id: "sa-2",
        title: "Run the tests",
        agentType: null,
        prompt: null,
        status: "failed",
        startedAt: "2026-12-12T09:20:02.000Z",
        endedAt: "2026-12-12T09:20:12.000Z",
        steps: [{ id: "s3", kind: "command", text: "bun test" }],
        error: "Process exited with code 1",
      },
      {
        id: "sa-3",
        title: "Background task",
        agentType: "general",
        prompt: "Watch",
        status: "running",
        startedAt: "2026-12-12T09:20:03.000Z",
        endedAt: null,
        steps: [],
        error: null,
        background: true,
        taskId: "task-1",
      },
    ],
  }),
  reply("rt-tools-answer", "Done. One tool failed; see the steps.", {
    turnId: "rt-turn-tools",
    createdAt: "2026-12-12T09:20:20.000Z",
    trace: {
      startedAt: traceStart,
      endedAt: "2026-12-12T09:20:20.000Z",
      steps: [
        {
          id: "t1",
          kind: "tool",
          text: "Read src/main.rs",
          activity: "reading",
          targets: ["/Users/test/project/src/main.rs"],
          startedAt: "2026-12-12T09:20:01.000Z",
          endedAt: "2026-12-12T09:20:02.000Z",
        },
        {
          id: "t2",
          kind: "tool",
          text: "Ran cargo test",
          activity: "running",
          command: "cargo test",
          startedAt: "2026-12-12T09:20:03.000Z",
          endedAt: "2026-12-12T09:20:08.000Z",
          failed: true,
          error: "error[E0425]: cannot find value `x` in this scope",
        },
        {
          id: "t3",
          kind: "tool",
          text: "Edited src/lib.rs",
          activity: "editing",
          targets: ["src/lib.rs"],
          startedAt: "2026-12-12T09:20:09.000Z",
          endedAt: "2026-12-12T09:20:10.000Z",
        },
        {
          id: "t4",
          kind: "tool",
          text: "Unknown tool activity",
          activity: "teleporting",
          startedAt: "2026-12-12T09:20:11.000Z",
          endedAt: null,
        },
      ],
      tokens: 12_345,
      costUsd: 0.12,
    },
  }),
  reply("rt-failed", "The command failed halfway.", { status: "failed" }),
  reply("rt-interrupted", "Stopped by the user while writing", { status: "interrupted" }),
  reply("rt-plan", "", {
    itemType: "plan",
    plan: {
      explanation: "Fix the renderer",
      steps: [
        { id: "p1", text: "Write the fixture", status: "completed" },
        { id: "p2", text: "Render it", status: "inProgress" },
        { id: "p3", text: "Fix errors", status: "pending" },
      ],
    },
  }),
];

export const STREAMING_STAGES: string[] = [
  "## Streaming\n\nUnclosed **bold and `code",
  "## Streaming\n\n```ts\nconst a = 1;\nconst b = ",
  "## Streaming\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n| 3 |",
  "## Streaming\n\n```mermaid\nflowchart LR\n  A --> B\n  B -->",
  "## Streaming\n\n```html\n<div style='color:red'>partial <b>html",
  "## Streaming\n\n$$\n\\int_0^1 x",
  "## Streaming\n\n- item\n  - nested [link](https://exa",
  "## Streaming\n\nDone.\n\n```ts\nconst a = 1;\n```\n\n| A | B |\n| --- | --- |\n| 1 | 2 |",
];

export function streamingConversation(stage: string): ConversationMessage[] {
  return [
    user("rt-stream-u", "Stream a long reply."),
    {
      id: "rt-stream",
      turnId: "rt-turn-stream",
      author: "assistant",
      text: stage,
      createdAt: at(),
      status: "streaming",
    },
  ];
}

export const PENDING_CONFIRM_BLOCK: ConversationUiBlock = {
  version: 1,
  blockId: "reply-types-pending-confirm",
  spec: {
    type: "confirm",
    title: "Push 3 commits to main?",
    fields: [
      { label: "Branch", value: "main" },
      { label: "Remote", select: "remote", options: ["codebot", "origin"] },
    ],
    preview: "```diff\n- old\n+ new\n```",
    actions: [
      { id: "push", label: "Push", style: "primary" },
      { id: "cancel", label: "Cancel", style: "ghost" },
    ],
  },
  state: { status: "pending" },
};

export const PENDING_API_KEY_BLOCK: ConversationUiBlock = {
  version: 1,
  blockId: "reply-types-api-key",
  apiKey: true,
  spec: {
    type: "form",
    title: "OpenAI API key",
    submit: "Save key",
    fields: [
      { id: "key", kind: "text", label: "OPENAI_API_KEY", secret: true, required: true, placeholder: "sk-..." },
      { id: "scope", kind: "segmented", label: "Use for", options: ["This agent", "All agents"], value: "This agent" },
    ],
  },
  state: { status: "pending" },
};

export function uiBlockPrompt(block: ConversationUiBlock): Extract<AgentEvent, { type: "prompt" }> {
  return {
    type: "prompt",
    requestId: block.blockId,
    agentId: REPLY_TYPES_AGENT_ID,
    threadId: "thread-chief",
    turnId: `turn-${block.blockId}`,
    questions: uiBlockFallbackQuestions(block.spec),
  };
}

export const PENDING_QUESTIONS_PROMPT: Extract<AgentEvent, { type: "prompt" }> = {
  type: "prompt",
  requestId: "reply-types-questions",
  agentId: REPLY_TYPES_AGENT_ID,
  threadId: "thread-chief",
  turnId: "turn-reply-types-questions",
  questions: [
    {
      id: "db",
      header: "Database",
      question: "Which database should I use?",
      isSecret: false,
      options: [
        { label: "SQLite", description: "Local file" },
        { label: "Postgres", description: "Server" },
      ],
    },
    {
      id: "token",
      header: "Token",
      question: "Paste the deploy token",
      isSecret: true,
      options: [],
    },
  ],
};

export function replyTypesMessages(messages: ConversationMessage[] = REPLY_TYPES_CONVERSATION): AgentMessage[] {
  return toAgentMessages(messages, REPLY_TYPES_AGENT_ID);
}

export const REPLY_TYPES_PINNED = ["rt-markdown", "rt-code"];
