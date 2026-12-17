// Prints the capability names the WebRTC transport reads (for `src/caps.rs`):
//   $OBC/tools/heavy.sh bun crates/team-webrtc/tests/ts/print-capabilities.ts
import { AGENT_BACKGROUND_WORK_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/agent-background-work-v1";
import { AGENT_PENDING_RUNTIME_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/agent-pending-runtime-v1";
import { AGENT_SUBAGENT_TURNS_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/agent-subagent-turns-v1";
import { AGENT_TASK_UI_BLOCKS_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/agent-task-ui-blocks-v1";
import * as current from "../../../../packages/contracts/src/team-protocol/current";
import { MCP_MANY_SERVERS_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/mcp-many-servers-v1";
import { PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/provider-account-usage-details-v1";
import { PROVIDER_MANY_ACCOUNTS_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/provider-many-accounts-v1";
import {
  QUEUE_HOLD_CAPABILITY,
  QUEUE_HOLD_SIGN_IN_CAPABILITY,
} from "../../../../packages/contracts/src/team-protocol/queue-hold-v1";
import { ROUTINE_RESULTS_WHATSAPP_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/routine-results-whatsapp-v1";
import { STORAGE_WORKFLOW_FILES_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/storage-workflow-files-v1";
import { TEAM_LOCAL_PROVIDERS_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/v5";
import { TEAM_CURSOR_CLINE_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/v6";
import { TEAM_PI_MUSE_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/v7";
import { TEAM_OPEN_PROVIDERS_CAPABILITY } from "../../../../packages/contracts/src/team-protocol/v8";

const names: Record<string, string> = {
  AGENT_BACKGROUND_WORK_CAPABILITY,
  AGENT_PENDING_RUNTIME_CAPABILITY,
  AGENT_SUBAGENT_TURNS_CAPABILITY,
  AGENT_TASK_UI_BLOCKS_CAPABILITY,
  MCP_MANY_SERVERS_CAPABILITY,
  PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY,
  PROVIDER_MANY_ACCOUNTS_CAPABILITY,
  QUEUE_HOLD_CAPABILITY,
  QUEUE_HOLD_SIGN_IN_CAPABILITY,
  ROUTINE_RESULTS_WHATSAPP_CAPABILITY,
  STORAGE_WORKFLOW_FILES_CAPABILITY,
  TEAM_LOCAL_PROVIDERS_CAPABILITY,
  TEAM_CURSOR_CLINE_CAPABILITY,
  TEAM_PI_MUSE_CAPABILITY,
  TEAM_OPEN_PROVIDERS_CAPABILITY,
};
for (const [key, value] of Object.entries(current))
  if (key.endsWith("_CAPABILITY") && typeof value === "string") names[key] = value;
for (const [key, value] of Object.entries(names).sort())
  console.log(`pub const ${key}: &str = ${JSON.stringify(value)};`);
