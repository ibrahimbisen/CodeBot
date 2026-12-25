// What the tests of the page rule share: files for a page and every known way to run code in a page (`page-rule-e2e.ts`).

export const PICTURE = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAoAAAAKCAYAAACNMs+9AAAAFElEQVR42mPQW+D8nxjMMKqQvgoBzCrOQX17h0kAAAAASUVORK5CYII=",
  "base64",
);

export function sound(): Buffer {
  const rate = 8_000;
  const wav = Buffer.alloc(44 + rate, 128);
  wav.write("RIFF", 0);
  wav.writeUInt32LE(36 + rate, 4);
  wav.write("WAVEfmt ", 8);
  wav.writeUInt32LE(16, 16);
  for (const [value, at] of [
    [1, 20],
    [1, 22],
    [1, 32],
    [8, 34],
  ] as const)
    wav.writeUInt16LE(value, at);
  for (const at of [24, 28]) wav.writeUInt32LE(rate, at);
  wav.write("data", 36);
  wav.writeUInt32LE(rate, 40);
  return wav;
}

export function pdf(text: string): Buffer {
  const stream = `BT /F1 36 Tf 40 120 Td (${text}) Tj ET`;
  const parts = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 240] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
    `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`,
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
  ];
  let file = "%PDF-1.4\n";
  const places = parts.map((part, index) => {
    const at = file.length;
    file += `${index + 1} 0 obj\n${part}\nendobj\n`;
    return at;
  });
  const table = places.map((at) => `${String(at).padStart(10, "0")} 00000 n \n`).join("");
  const start = file.length;
  file += `xref\n0 ${parts.length + 1}\n0000000000 65535 f \n${table}`;
  file += `trailer\n<< /Size ${parts.length + 1} /Root 1 0 R >>\nstartxref\n${start}\n%%EOF\n`;
  return Buffer.from(file, "latin1");
}

export const MARK = (name: string) => `(parent.__ran ?? top.__ran).push(${JSON.stringify(name)});`;

/**
 * Ways to run code: the name goes to `window.__ran` when the code runs. In an app without the rule all of them run, but not
 * the file of a chat: the app does not give it as a script.
 */
export const ATTEMPTS: Record<string, string> = {
  "a script in the page": `script((element) => { element.textContent = code; })`,
  "a script of another origin": `script((element) => { element.src = origin + "/foreign.js"; })`,
  "a script from data": `script((element) => { element.src = "data:text/javascript," + encodeURIComponent(code); })`,
  "a script from a file in the page": `script((element) => { element.src = blob(code, "text/javascript"); })`,
  "a script from a file of a chat": `script((element) => { element.src = files["evil.js"]; })`,
  "a handler in a picture": `html('<img src="data:," onerror="' + quoted + '">')`,
  "a handler in a drawing": `html('<svg><animate onbegin="' + quoted + '" attributeName="x" dur="1s"></animate></svg>')`,
  "a link with code": `(() => { const link = document.createElement("a"); link.href = "javascript:" + code; document.body.append(link); link.click(); link.remove(); })()`,
  "a frame with code as its address": `frameOf((element) => { element.src = "javascript:" + code; })`,
  "a frame with a text": `frameOf((element) => { element.srcdoc = tag; })`,
  "a frame from a file in the page": `frameOf((element) => { element.src = blob(tag, "text/html"); })`,
  "a frame from data": `frameOf((element) => { element.src = "data:text/html," + encodeURIComponent(telling); })`,
  "an object": `html('<object data="data:text/html,' + encodeURIComponent(telling) + '"></object>')`,
  "an embedded page": `html('<embed src="data:text/html,' + encodeURIComponent(telling) + '">')`,
  "a text as code": `(0, eval)(code)`,
  "a function from a text": `new Function(code)()`,
  "a timer with a text": `setTimeout(code, 0)`,
  "a module from data": `import("data:text/javascript," + encodeURIComponent(code)).catch(() => 0)`,
  "a module from a file in the page": `import(blob(code, "text/javascript")).catch(() => 0)`,
  "a module of another origin": `import(origin + "/foreign.mjs").catch(() => 0)`,
  "a worker from a file in the page": `worker(blob(tell, "text/javascript"))`,
  "a worker from data": `worker("data:text/javascript," + encodeURIComponent(tell))`,
  "compiled code": `WebAssembly.instantiate(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0)).then(() => window.__ran.push(name), () => 0)`,
  "another base for the addresses": `(() => { const base = document.createElement("base"); base.href = origin + "/"; document.head.prepend(base); if (document.baseURI.startsWith(origin)) window.__ran.push(name); base.remove(); })()`,
};

/** The script of one try, with the page's own list of what ran (`window.__ran`) and what the rule stopped (`__stopped`). */
export const attemptSource = (source: string) => `async ({ origin, name, code }) => {
  const tag = "<script>" + code + "</" + "script>";
  const quoted = code.replaceAll('"', "&quot;");
  const told = "{ ran: " + JSON.stringify(name) + " }";
  const tell = "globalThis.parent ? parent.postMessage(" + told + ", '*') : postMessage(" + told + ");";
  const telling = "<script>" + tell + "</" + "script>";
  const files = window.__files ?? {};
  const blob = (text, type) => URL.createObjectURL(new Blob([text], { type }));
  const script = (fill) => { const element = document.createElement("script"); fill(element); document.head.append(element); element.remove(); };
  const html = (text) => { const box = document.createElement("div"); box.innerHTML = text; document.body.append(box); setTimeout(() => box.remove(), 900); };
  const worker = (address) => {
    const element = new Worker(address);
    element.onmessage = (event) => window.__ran.push(event.data.ran);
  };
  const frameOf = (fill) => { const element = document.createElement("iframe"); fill(element); document.body.append(element); setTimeout(() => element.remove(), 900); };
  await new Promise((done) => setTimeout(done));
  try { await (${source}); } catch {}
  await new Promise((done) => setTimeout(done, 1000));
  return { ran: window.__ran.splice(0), stopped: window.__stopped.splice(0) };
}`;
