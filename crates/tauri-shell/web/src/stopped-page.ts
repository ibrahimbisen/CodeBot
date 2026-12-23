const link = document.getElementById("reload");
const query = new URLSearchParams(window.location.search);
query.set("restarted", "1");
if (link instanceof HTMLAnchorElement) link.href = `./index.html?${query}`;
