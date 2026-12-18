type Access = "unknown" | "allowed" | "denied";

interface ShareRequest {
  kind: "messages" | "mail";
  to?: string | null;
  subject: string;
  body: string;
}

function access(value: unknown): Access {
  return value === "allowed" || value === "denied" ? value : "unknown";
}

export function installLocalPeople(target: Window = window, userAgent = navigator.userAgent): void {
  const tauri = target.__TAURI__;
  if (!tauri || "codebotLocalPeople" in target || !/\bMacintosh\b/u.test(userAgent)) return;
  const shell = tauri;
  const local = {
    contactsAccess: async () => access(await shell.core.invoke("shell_contacts_status")),
    askContacts: async () => access(await shell.core.invoke("shell_contacts_ask")),
    findContacts: async (query: string) => {
      const found = await shell.core.invoke("shell_contacts_find", { query });
      return Array.isArray(found) ? found : [];
    },
    shareLink: async (request: ShareRequest) => {
      await shell.core.invoke("shell_share_link", {
        kind: request.kind,
        to: request.to ?? null,
        subject: request.subject,
        body: request.body,
      });
    },
  };
  Object.defineProperty(target, "codebotLocalPeople", { configurable: false, writable: false, value: local });
}
