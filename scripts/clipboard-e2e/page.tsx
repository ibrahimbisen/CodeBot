import { Toaster } from "@codebot/ui";
import { copyText } from "@codebot/ui/clipboard";
import { ComposerEditor } from "@codebot/ui/features/conversation/ComposerEditor";
import { MessageSelectionActions } from "@codebot/ui/features/conversation/SelectionActions";
import { render } from "@solidjs/web";
import { createSignal } from "solid-js";
import "../../src/renderer/src/clipboard";
import { createComposerReturnFocus } from "../../src/renderer/src/features/conversation/composer-return-focus";
import "../../src/renderer/src/selection-keeper";

declare global {
  interface Window {
    copyForTest: (text: string) => Promise<boolean>;
    pastedFiles: string[];
  }
}

const noop = () => undefined;
window.pastedFiles = [];
window.copyForTest = copyText;

function ClipboardPage() {
  const [value, setValue] = createSignal("");
  createComposerReturnFocus(() => false);
  return (
    <div class="server-connection-workspace">
      <div class="message-entry">
        <p data-selection-message-id="message-1">The agent writes this answer while a person selects a part of it.</p>
      </div>
      <div class="composer-wrap">
        <ComposerEditor
          agentId="agent-1"
          agents={[]}
          attachments={[]}
          value={value()}
          placeholder="Message"
          ariaLabel="Message"
          disabled={false}
          onValueChange={setValue}
          onSubmit={noop}
          onOpenAttachment={noop}
          onPasteFiles={async (files) => {
            window.pastedFiles.push(...files.map((file) => file.name));
            return undefined;
          }}
        />
      </div>
      <MessageSelectionActions contextKey="chat-1" disabled={false} onSend={async () => true} />
      <Toaster />
    </div>
  );
}

const root = document.querySelector("#root");
if (root) render(() => <ClipboardPage />, root);
