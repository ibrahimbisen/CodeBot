// biome-ignore-all lint: recorder script, run by hand with bun; it feeds loose values to the code under test.
// Records the TS behavior of the Library tools of the agents (`list_library_folders`, `organize_library`, the folder of
// `attach_files_to_response`) for the Rust parity test of `crates/core/src/channels/storage/library_tools.rs`.
// Run from the repo root:  bun crates/core/tests/ts/record-library-tools.ts
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Effect } from "effect";
import {
  libraryFileAgents,
  libraryFileWorkflows,
  listLibraryFolders,
  organizeLibrary,
  placeInLibraryFolder,
} from "../../../../src/backend/agent/library-folder-tools";
import { LibraryFoldersStore } from "../../../../src/backend/library-folders-store";
import { LibraryFoldersService } from "../../../../src/main/library-folders-service";

const folder = mkdtempSync(join(tmpdir(), "library-tools-"));
const sent = "2026-02-01T00:00:00.000Z";
const file = (id: string, agentId: string | null, source: "attachment" | "generated") => ({
  attachment: { id, name: `${id}.txt`, size: 1, kind: "file" },
  path: `/files/${id}/${id}.txt`,
  source,
  messageId: source === "attachment" ? `m-${id}` : null,
  agentId,
  createdAt: source === "attachment" ? sent : null,
});
const stored = [
  file("att1", "a1", "attachment"),
  file("att2", "a2", "attachment"),
  file("gen1", null, "generated"),
  file("gen2", "a1", "generated"),
  file("gen3", null, "generated"),
  file("gen4", null, "generated"),
  file("att1", "a1", "attachment"),
];
const flow = { id: "wf1", name: "Flow", folder: { id: "f1", name: "Team" } };
const workflowFiles = ["gen1", "gen4"].map((attachmentId) => ({ attachmentId, workflow: flow, createdAt: sent }));
const rows = stored.map((entry) => ({
  id: entry.attachment.id,
  agentId: entry.agentId,
  ...(workflowFiles.some((made) => made.attachmentId === entry.attachment.id) ? { workflow: flow } : {}),
}));

const store = new LibraryFoldersStore(join(folder, "folders.json"));
await Effect.runPromise(store.initialize());
const library = new LibraryFoldersService({
  store,
  storage: { hostFiles: () => Effect.succeed({ scannedAt: "2026-03-01T00:00:00.000Z", files: rows }), invalidate() {} } as any,
  agents: () => [{ id: "a1" }, { id: "a2" }],
}).forAgents();

const calls: { agentId: string; tool: "list" | "organize" | "attach"; arguments: any }[] = [
  { agentId: "a1", tool: "list", arguments: {} },
  { agentId: "a1", tool: "organize", arguments: { action: "create", folder: "Reports/2026", files: ["att1", "att1"] } },
  { agentId: "a1", tool: "organize", arguments: { action: "create", folder: " reports / 2026 " } },
  { agentId: "a1", tool: "list", arguments: { folder: "reports" } },
  { agentId: "a1", tool: "organize", arguments: { action: "place", files: ["gen2"], to: "Reports/New" } },
  { agentId: "a1", tool: "organize", arguments: { action: "place", files: ["att2"], to: "Reports" } },
  { agentId: "a1", tool: "organize", arguments: { action: "place", files: ["nope"], to: "Reports" } },
  { agentId: "a1", tool: "organize", arguments: { action: "place", files: ["gen3"], to: "Reports" } },
  { agentId: "a1", tool: "organize", arguments: { action: "place", files: ["gen1"], to: "From flows" } },
  { agentId: "a1", tool: "organize", arguments: { action: "place", to: "Reports" } },
  { agentId: "a1", tool: "organize", arguments: { action: "place", files: [], to: "Reports" } },
  { agentId: "a2", tool: "organize", arguments: { action: "place", files: ["gen1"], to: "Mine" } },
  { agentId: "a2", tool: "organize", arguments: { action: "place", files: ["gen1"] } },
  { agentId: "a2", tool: "organize", arguments: { action: "place", files: ["att1"] } },
  { agentId: "a2", tool: "list", arguments: {} },
  { agentId: "a1", tool: "organize", arguments: { action: "rename", folder: "Reports/New", name: "2026" } },
  { agentId: "a1", tool: "organize", arguments: { action: "rename", folder: "Reports/New", name: "a/b" } },
  { agentId: "a1", tool: "organize", arguments: { action: "rename", folder: "Reports/New", name: "  " } },
  { agentId: "a1", tool: "organize", arguments: { action: "rename", folder: "Reports/New" } },
  { agentId: "a1", tool: "organize", arguments: { action: "rename", name: "Old" } },
  { agentId: "a1", tool: "organize", arguments: { action: "rename", folder: "Reports/New", name: "Old" } },
  { agentId: "a1", tool: "organize", arguments: { action: "move", folder: "Reports/Old" } },
  { agentId: "a1", tool: "organize", arguments: { action: "move", folder: "Old", to: "Reports/2026" } },
  { agentId: "a1", tool: "organize", arguments: { action: "move", folder: "Reports", to: "Reports/2026" } },
  { agentId: "a1", tool: "organize", arguments: { action: "move", folder: "Reports/2026/Old", to: "Nowhere" } },
  { agentId: "a1", tool: "organize", arguments: { action: "create", folder: "a/b/c/d/e/f" } },
  { agentId: "a1", tool: "organize", arguments: { action: "create", folder: " / " } },
  { agentId: "a1", tool: "organize", arguments: { action: "create", folder: "Empty", files: [] } },
  { agentId: "a1", tool: "organize", arguments: { action: "create" } },
  { agentId: "a1", tool: "attach", arguments: { folder: "Reports/2026/Sent", files: ["att1"] } },
  { agentId: "a1", tool: "attach", arguments: { folder: "reports/2026/sent", files: ["att1"] } },
  { agentId: "a1", tool: "attach", arguments: { folder: "", files: ["att1"] } },
  { agentId: "a1", tool: "list", arguments: {} },
  { agentId: "a1", tool: "list", arguments: { folder: "Reports/2026" } },
  { agentId: "a1", tool: "list", arguments: { folder: "Nope" } },
  { agentId: "a1", tool: "organize", arguments: { action: "delete", folder: "Reports" } },
  { agentId: "a1", tool: "organize", arguments: { action: "delete", folder: "Reports" } },
  { agentId: "a1", tool: "organize", arguments: { action: "place", files: ["gen1"] } },
  { agentId: "a1", tool: "list", arguments: {} },
];

async function answer({ agentId, tool, arguments: args }: (typeof calls)[number]) {
  try {
    if (tool === "attach") return { ok: await Effect.runPromise(placeInLibraryFolder(library, agentId, args.folder, args.files)) };
    if (tool === "organize") return { ok: await Effect.runPromise(organizeLibrary(library, agentId, args, stored as any)) };
    const agents = await Effect.runPromise(libraryFileAgents(library, stored as any));
    const workflows = await Effect.runPromise(libraryFileWorkflows(library, stored as any));
    return { ok: listLibraryFolders(library.getSnapshot(), stored as any, agents, workflows, agentId, args.folder) };
  } catch (error: any) {
    return { error: (error?.cause ?? error).message };
  }
}

const steps: unknown[] = [];
for (const call of calls) steps.push({ ...call, ...(await answer(call)) });
rmSync(folder, { recursive: true });
const target = `${process.cwd()}/crates/core/tests/fixtures/library-tools.json`;
writeFileSync(target, `${JSON.stringify({ stored, workflowFiles, steps }, null, 1)}\n`);
console.log(`wrote ${steps.length} steps`);
