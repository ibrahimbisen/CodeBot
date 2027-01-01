const SERVER = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
const SECRET = /^[A-Za-z0-9_-]{32,64}$/;

const CHAT_PREFIX = "Chat: ";

const show = (id) => {
  document.getElementById(id).hidden = false;
};

function isPhone() {
  const agent = navigator.userAgent;
  return /iPhone|iPad|iPod|Android/.test(agent) || (agent.includes("Macintosh") && navigator.maxTouchPoints > 1);
}

function readLink() {
  const fields = new URLSearchParams(location.hash.slice(1));
  const server = fields.get("server") ?? "";
  const fingerprint = fields.get("fingerprint") ?? "";
  const invite = fields.get("invite") ?? "";
  return SERVER.test(server) && SECRET.test(fingerprint) && SECRET.test(invite)
    ? { server, fingerprint, invite }
    : null;
}

function readNames(preview) {
  const host = typeof preview.hostName === "string" ? preview.hostName : "";
  const chat = preview.chatName ?? (host.startsWith(CHAT_PREFIX) ? host.slice(CHAT_PREFIX.length) : undefined);
  return { "{name}": preview.fromName, "{chat}": chat, "{server}": chat === undefined && host ? host : undefined };
}

function namesText(line, names) {
  if (typeof names["{server}"] === "string") return line.dataset.server;
  return typeof names["{name}"] === "string" ? line.dataset.text : "{chat}";
}

function showNames(preview) {
  const names = readNames(preview);
  if (typeof (names["{chat}"] ?? names["{server}"]) !== "string") return;
  const line = document.getElementById("invites");
  const parts = namesText(line, names).split(/(\{name\}|\{chat\}|\{server\})/);
  line.replaceChildren(
    ...parts.map((part) => {
      if (!Object.hasOwn(names, part)) return part;
      const name = document.createElement("bdi");
      name.textContent = names[part];
      return name;
    }),
  );
  line.hidden = false;
}

async function readPreview(invite) {
  try {
    const answer = await fetch("/v2/remote/invites/preview", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ token: invite }),
      credentials: "omit",
    });
    const preview = await answer.json();
    if (answer.status === 404) return null;
    return answer.ok ? preview : {};
  } catch {
    return {};
  }
}

async function start() {
  const link = readLink();
  const preview = link ? await readPreview(link.invite) : null;
  if (!link || !preview) {
    show("dead");
    return;
  }
  showNames(preview);
  const address = new URLSearchParams({ api: location.origin, ...link });
  document.getElementById("open").href = `codebot://join?${address}`;
  show("app");
  show(isPhone() ? "phone" : "computer");
}

addEventListener("hashchange", () => location.reload());
await start();

export {};
