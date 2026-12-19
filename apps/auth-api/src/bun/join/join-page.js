const SERVER = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
const SECRET = /^[A-Za-z0-9_-]{32,64}$/;

const show = (id) => {
  document.getElementById(id).hidden = false;
};

function readLink() {
  const fields = new URLSearchParams(location.hash.slice(1));
  const server = fields.get("server") ?? "";
  const fingerprint = fields.get("fingerprint") ?? "";
  const invite = fields.get("invite") ?? "";
  return SERVER.test(server) && SECRET.test(fingerprint) && SECRET.test(invite)
    ? { server, fingerprint, invite }
    : null;
}

function showNames(preview) {
  const names = { "{name}": preview.fromName, "{chat}": preview.chatName };
  if (typeof names["{chat}"] !== "string") return;
  const line = document.getElementById("invites");
  const parts = typeof names["{name}"] === "string" ? line.dataset.text.split(/(\{name\}|\{chat\})/) : ["{chat}"];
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
  if (!navigator.userAgent.includes("Macintosh") || navigator.maxTouchPoints > 1) {
    show("phone");
    return;
  }
  const address = new URLSearchParams({ api: location.origin, ...link });
  document.getElementById("open").href = `codebot://join?${address}`;
  show("mac");
}

addEventListener("hashchange", () => location.reload());
await start();

export {};
