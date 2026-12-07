// Security smoke test of a running MetaForge build, driven through the WebView2 DevTools protocol.
// Started by scripts/check-webview.ps1, which launches the app with a loopback-only debugging port.
// Usage: node scripts/check-webview.mjs <port> [screenshot.png]
import { writeFileSync } from "node:fs";

const port = Number(process.argv[2]);
const screenshotPath = process.argv[3];
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function findPage() {
  for (let attempt = 0; attempt < 120; attempt++) {
    try {
      const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
      const page = targets.find((target) => target.type === "page" && target.url.startsWith("http://tauri.localhost"));
      if (page) return page;
    } catch {
      // The app is still starting.
    }
    await sleep(500);
  }
  throw new Error("No MetaForge page appeared on the debugging port.");
}

const page = await findPage();
const socket = new WebSocket(page.webSocketDebuggerUrl);
await new Promise((resolve, reject) => {
  socket.onopen = resolve;
  socket.onerror = reject;
});
let nextId = 1;
const pending = new Map();
const events = [];
socket.onmessage = (message) => {
  const data = JSON.parse(message.data);
  if (data.id && pending.has(data.id)) {
    pending.get(data.id)(data);
    pending.delete(data.id);
  } else if (data.method) {
    events.push(data);
  }
};
const send = (method, params = {}) =>
  new Promise((resolve) => {
    const id = nextId++;
    pending.set(id, resolve);
    socket.send(JSON.stringify({ id, method, params }));
  });
// DevTools evaluations bypass the page's CSP unless told not to; every check below runs under the real CSP.
async function evaluate(expression) {
  const response = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true, allowUnsafeEvalBlockedByCSP: false });
  if (response.result?.exceptionDetails) return { threw: response.result.exceptionDetails.exception?.description ?? response.result.exceptionDetails.text };
  return response.result?.result?.value;
}
const invoke = (command, args = {}) =>
  evaluate(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${JSON.stringify(args)}).then(value => ({ ok: value }), error => ({ rejected: error }))`);
const notAllowed = (result) => typeof result?.rejected === "string" && result.rejected.includes("not allowed");

await send("Runtime.enable");
await send("Log.enable");
await sleep(4000); // let the app finish its own startup calls
const startupProblems = events.filter((event) => event.method === "Runtime.exceptionThrown" || (event.method === "Log.entryAdded" && event.params.entry.level === "error"));

const checks = [];
const check = (name, passed, detail) => checks.push({ name, passed: Boolean(passed), detail });

check("page is the bundled app origin", (await evaluate("location.origin")) === "http://tauri.localhost");
check("no errors or exceptions after startup", startupProblems.length === 0, startupProblems.map((e) => e.params.entry?.text ?? e.params.exceptionDetails?.text));
check("window.__TAURI__ is not injected", (await evaluate("typeof window.__TAURI__")) === "undefined");
check("Object.prototype is frozen", (await evaluate("Object.isFrozen(Object.prototype)")) === true);
check("eval is blocked by CSP", String(await evaluate("(() => { try { eval('1'); return 'ran' } catch (e) { return String(e) } })()")).startsWith("EvalError"));
check("new Function is blocked by CSP", String(await evaluate("(() => { try { new Function('return 1')(); return 'ran' } catch (e) { return String(e) } })()")).startsWith("EvalError"));
check(
  "inline scripts are blocked by CSP",
  await evaluate(`new Promise(r => { window.__inlineRan = false; const s = document.createElement('script'); s.textContent = 'window.__inlineRan = true'; document.head.appendChild(s); setTimeout(() => r(!window.__inlineRan), 300); })`),
);
check("remote fetch is blocked by CSP", String(await evaluate(`fetch('https://example.com/').then(() => 'loaded', e => 'blocked')`)) === "blocked");
check(
  "remote images are blocked by CSP",
  (await evaluate(`new Promise(r => { const i = new Image(); i.onload = () => r('loaded'); i.onerror = () => r('blocked'); i.src = 'https://example.com/x.png'; })`)) === "blocked",
);

const exiftool = await invoke("exiftool_status");
check("exiftool_status reports the bundled ExifTool", exiftool?.ok?.state === "ready", exiftool);
const pathAsId = await invoke("check_file", { id: "C:\\Windows\\win.ini" });
check("a path passed as a file id is rejected", pathAsId?.rejected?.code === "unknown_file", pathAsId);
for (const [command, args] of [
  ["plugin:dialog|open", { options: {} }],
  ["plugin:fs|read_file", { path: "C:\\Windows\\win.ini" }],
  ["plugin:event|emit", { event: "files-added", payload: { added: [], alreadyPresent: [], rejected: [] } }],
  ["plugin:window|set_title", { label: "main", value: "changed" }],
  ["plugin:webview|create_webview_window", { options: { label: "x", url: "https://example.com/" } }],
  ["not_a_command", {}],
]) {
  const result = await invoke(command, args);
  check(`JavaScript cannot call ${command}`, notAllowed(result), result);
}
const navigation = await evaluate(`new Promise(r => { location.href = 'https://example.com/'; setTimeout(() => r(location.origin), 1500); })`);
check("navigation to another origin is blocked", navigation === "http://tauri.localhost", navigation);
// WebView2 accepts this host (an invalid punycode label) but Rust's URL parser does not, and
// tauri-runtime-wry 2.13 allows every URL it cannot parse: only the native handler (webview_guard.rs)
// stops it. Where the page is is read from the debugging port, which an error page cannot answer for.
await evaluate(`(() => { location.href = 'http://xn--a/'; return true; })()`);
await sleep(2500);
const pageNow = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((target) => target.id === page.id);
check("navigation to a URL Rust cannot parse is blocked", pageNow?.url?.startsWith("http://tauri.localhost"), pageNow?.url);

if (screenshotPath) {
  const shot = await send("Page.captureScreenshot", { format: "png" });
  writeFileSync(screenshotPath, Buffer.from(shot.result.data, "base64"));
}
socket.close();

for (const { name, passed, detail } of checks) {
  console.log(`${passed ? "PASS" : "FAIL"}  ${name}${passed || detail === undefined ? "" : `  -> ${JSON.stringify(detail)}`}`);
}
const failed = checks.filter((c) => !c.passed).length;
console.log(failed === 0 ? `\nAll ${checks.length} checks passed.` : `\n${failed} of ${checks.length} checks FAILED.`);
process.exit(failed === 0 ? 0 : 1);
