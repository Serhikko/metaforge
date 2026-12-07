// End-to-end check of a built MetaForge, driven the way a person uses it, through the WebView2 DevTools
// protocol: real files are added through the Windows Open dialog, read tab by tab, cleaned, edited and
// saved through the review dialog and the Windows Save As dialog, and every saved file is checked with
// independent readers (the bundled ExifTool and qpdf, and a ZIP reader).
//
// Every fixture carries a script-injection payload (scripts/e2e-fixtures.mjs). The page must show it as
// text, never run it, and never turn it into an element or an attribute.
//
// Started by scripts/check-e2e.ps1, which launches the app with a loopback-only debugging port for each
// phase and closes it afterwards:
//   node scripts/check-e2e.mjs fixtures <work folder>
//   node scripts/check-e2e.mjs main <port> <work folder> <MetaForge process id>
//   node scripts/check-e2e.mjs restart <port> <work folder> <MetaForge process id>
// Each check prints "PASS  name" or "FAIL  name -> detail" and is added to <work folder>/results.jsonl;
// an observation that is not a check (such as a layout glitch) prints "NOTE  text" and changes no result.
// Exit code: 0 when every check of the phase passed, 1 when one failed, 2 when the phase could not finish.
/* global window, document, getComputedStyle, MutationObserver, HTMLInputElement, HTMLSelectElement, HTMLTextAreaElement */
import { spawn } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, extname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { PAYLOAD_TEXT, PAYLOAD_TRACE, RLO_MARK, VALUES, buildFixtures, qpdf, readTags, readZip, sha256, tagsHolding, visibleText } from "./e2e-fixtures.mjs";

const HELPER = join(dirname(fileURLToPath(import.meta.url)), "e2e-dialog.ps1");
const POWERSHELL = process.env.E2E_POWERSHELL || "powershell.exe";
const ELLIPSIS = String.fromCodePoint(0x2026);
const MIDDLE_DOT = String.fromCodePoint(0xb7);
const SAVE_AS = `Save as${ELLIPSIS}`;
const OPEN_TITLE = "Add files to MetaForge";
const TRACKED_ANSWER = 'Keep the tracked changes, with "Author" as their author and without dates';
const INSPECT_ONLY = "MetaForge can show what it carries, but does not change it.";
const NEW_PDF_TITLE = "Harbour survey, revised";
const NEW_PICTURE_TITLE = "Lakeside harbour at dawn";
const CHOSEN_MODIFIED = "2021-01-15T10:20:30";
/** Names and values only the payload-bearing author, company, manager and custom fields of the Office fixtures hold. */
const OFFICE_PEOPLE = ["Alex Mercer", "Morgan Hale", "Northwind Research Lab", "NW-2026-01"];
/** Every payload value as the page must show it: whole, with its hidden characters as markers. */
const FULL_VALUES = Object.values(VALUES).map((value) => visibleText(value));
const LABELS = { pdf: "PDF", docx: "Word", tracked: "Word with tracked changes", xlsx: "Excel", pptx: "PowerPoint", jpeg: "JPEG", png: "PNG", mp4: "MP4", wav: "WAV", mp3: "MP3" };
const ROUTES = { pdf: "PDF", office: "Office", image: "Media or other", video: "Media or other", audio: "Media or other" };
/** Tags a fixture was given on purpose (besides those holding the payload): none may survive a strip. */
const PLANTED = (key) =>
  /^(GPS|IPTC|XMP-[\w-]+|UserData|ItemList):/.test(key) ||
  ["IFD0:Make", "IFD0:Model", "ExifIFD:DateTimeOriginal", "File:Comment"].includes(key);

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const [mode, ...args] = process.argv.slice(2);
let resultsFile = null;
let failures = 0;

// ---------------------------------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------------------------------

/** Text for the console and the results file: hidden characters as markers, everything else plain ASCII. */
function printable(value) {
  const text = typeof value === "string" ? value : (JSON.stringify(value) ?? String(value));
  return visibleText(text).replace(/[^\x20-\x7e]/gu, (character) => `<U+${character.codePointAt(0).toString(16).toUpperCase().padStart(4, "0")}>`);
}

function check(name, passed, detail) {
  const ok = Boolean(passed);
  if (!ok) failures++;
  const shown = ok ? undefined : printable(detail === undefined ? "(no detail)" : detail).slice(0, 900);
  console.log(ok ? `PASS  ${name}` : `FAIL  ${name} -> ${shown}`);
  if (resultsFile) appendFileSync(resultsFile, `${JSON.stringify({ phase: mode, name, passed: ok, detail: shown })}\n`, "utf8");
  return ok;
}

/** An observation that is not one of the checks (it does not change the result), printed as "NOTE  text". */
function note(text) {
  console.log(`NOTE  ${printable(text)}`);
  if (resultsFile) appendFileSync(resultsFile, `${JSON.stringify({ phase: mode, note: printable(text) })}\n`, "utf8");
}

const message = (error) => (error instanceof Error ? error.message : String(error));

// ---------------------------------------------------------------------------------------------------
// The page side. These functions run inside the app's page (they are sent as source text), so they use
// only what the page has. They read the page as a person sees it: by text, labels and roles.
// ---------------------------------------------------------------------------------------------------

function pageLibrary() {
  if (window.__e2e) return "kept";
  const norm = (text) => (text ?? "").replace(/\s+/g, " ").trim();
  const rlo = String.fromCodePoint(0x202e);
  const urlAttributes = new Set(["href", "src", "action", "formaction", "xlink:href", "data", "srcdoc", "poster", "background"]);
  const activeTags = new Set(["script", "iframe", "frame", "object", "embed", "base"]);
  const seen = { violations: [], suspicious: [], read: { violations: 0, suspicious: 0 }, watched: new Map() };

  const describe = (element) => `<${element.tagName.toLowerCase()}${[...element.attributes].map((attribute) => ` ${attribute.name}`).join("")}>`;
  const dangers = (element) => {
    const found = [];
    const tag = element.tagName.toLowerCase();
    if (activeTags.has(tag)) found.push(`${tag} element`);
    if (tag === "img" && element.getAttribute("src") === "x") found.push("img src=x");
    for (const attribute of element.attributes) {
      const name = attribute.name.toLowerCase();
      if (name.startsWith("on")) found.push(`${name} attribute`);
      if (urlAttributes.has(name) && /^\s*javascript:/i.test(attribute.value)) found.push(`${name}=javascript:`);
    }
    return found.map((reason) => `${reason} on ${describe(element)}`);
  };

  // Everything added to the page from now on, and every attribute set on it.
  new MutationObserver((records) => {
    for (const record of records) {
      if (record.type === "attributes") {
        const name = (record.attributeName ?? "").toLowerCase();
        const value = record.target.getAttribute(record.attributeName) ?? "";
        const bad =
          name.startsWith("on") ||
          (urlAttributes.has(name) && /^\s*javascript:/i.test(value)) ||
          (name === "src" && record.target.tagName === "IMG" && value === "x");
        if (bad) seen.suspicious.push(`${name} set on ${describe(record.target)}`);
        continue;
      }
      for (const node of record.addedNodes) {
        for (const [text, shown] of seen.watched) if (!shown && (node.textContent ?? "").includes(text)) seen.watched.set(text, true);
        if (node.nodeType !== 1) continue;
        for (const element of [node, ...node.querySelectorAll("*")]) seen.suspicious.push(...dangers(element));
      }
    }
  }).observe(document.documentElement, { subtree: true, childList: true, attributes: true });
  document.addEventListener("securitypolicyviolation", (event) => seen.violations.push(`${event.violatedDirective} blocked ${event.blockedURI || "inline code"}`), true);

  const visible = (element) => {
    const rect = element.getBoundingClientRect();
    if (rect.width === 0 && rect.height === 0) return false;
    const style = getComputedStyle(element);
    return style.visibility !== "hidden" && style.display !== "none";
  };
  const matches = (text, spec) => (spec.prefix ? text.startsWith(spec.text) : text === spec.text);
  // While a modal dialog is open, only it can be used.
  const root = (spec) => (spec.anywhere ? document : (document.querySelector("dialog[open]") ?? document));
  const inspectorSection = () => document.querySelector('section[aria-label="Inspector"]');
  const panel = () => inspectorSection()?.querySelector('[role="tabpanel"]') ?? null;

  function candidates(spec) {
    const all = (selector) => [...root(spec).querySelectorAll(selector)];
    const labels = () => all("label").filter((label) => matches(norm(label.textContent), spec));
    switch (spec.kind) {
      case "button":
        return all("button").filter((button) => matches(norm(button.textContent), spec));
      case "aria":
        return all("[aria-label]").filter((element) => element.getAttribute("aria-label") === spec.text);
      case "label":
        return labels();
      case "tab":
        return all('[role="tab"]').filter((tab) => matches(norm(tab.firstChild?.textContent), spec));
      case "file":
        return all('aside[aria-label="Files"] li > button:not([aria-label])').filter((button) => norm(button.querySelector("span > span")?.textContent) === spec.text);
      case "select":
        return all("label[for]")
          .filter((label) => matches(norm(label.textContent), spec))
          .map((label) => document.getElementById(label.htmlFor))
          .filter((element) => element?.tagName === "SELECT");
      case "checkbox":
        return labels()
          .map((label) => label.querySelector('input[type="checkbox"]'))
          .filter(Boolean);
      case "labelled":
        return labels()
          .map((label) => label.querySelector("input, textarea, select"))
          .filter(Boolean);
      case "field":
        return all("input, textarea").filter((element) => element.getAttribute("aria-label") === spec.text);
      case "row":
        return all('[role="table"][aria-label="All tags"] [role="row"]');
      default:
        return [];
    }
  }
  const find = (spec) => {
    const list = candidates(spec);
    return list.find(visible) ?? list[0] ?? null;
  };

  // The panel that scrolls the element: the nearest ancestor that scrolls, below the window itself.
  const scroller = (element) => {
    for (let node = element.parentElement; node && node !== document.body && node !== document.documentElement; node = node.parentElement) {
      if (/(auto|scroll)/.test(getComputedStyle(node).overflowY) && node.scrollHeight > node.clientHeight) return node;
    }
    return null;
  };
  // Scrolls the panels that hold the element until it is in view, as a person would with the mouse wheel.
  // The window itself is never scrolled: in this app only panels scroll.
  const reveal = (element, where) => {
    for (let node = scroller(element); node; node = scroller(node)) {
      const box = node.getBoundingClientRect();
      const rect = element.getBoundingClientRect();
      if (where === "top") node.scrollTop += rect.top - box.top - 8;
      else if (rect.top < box.top || rect.bottom > box.bottom) node.scrollTop += rect.top + rect.height / 2 - (box.top + box.height / 2);
    }
  };

  window.__e2e = {
    /** Where a person would click the element, and whether they could. */
    target(spec) {
      const element = find(spec);
      if (!element) return { found: false };
      reveal(element, "center");
      const rect = element.getBoundingClientRect();
      const x = rect.left + rect.width / 2;
      const y = rect.top + rect.height / 2;
      const hit = document.elementFromPoint(x, y);
      const control = element.matches("label") ? element.querySelector("input, select, textarea") : element;
      const reachable = Boolean(hit) && (hit === element || element.contains(hit) || (hit.matches("label") && hit.contains(element)));
      return { found: true, x, y, reachable, disabled: Boolean(control?.disabled), text: norm(element.textContent).slice(0, 80) };
    },
    /** Selects the text of a focused box, so that typing replaces it. */
    prepareTyping(spec) {
      const element = find(spec);
      if (!element || document.activeElement !== element) return false;
      element.select();
      return true;
    },
    valueOf(spec) {
      return find(spec)?.value ?? null;
    },
    /** Starts noting whether `text` is ever added to the page, however briefly it stays. */
    watch(text) {
      seen.watched.set(text, false);
      return true;
    },
    wasShown(text) {
      return seen.watched.get(text) === true;
    },
    /** Scrolls the element's panel so that it starts at the top, as a person would to read it. */
    show(spec) {
      const element = find(spec);
      if (element) reveal(element, "top");
      return Boolean(element);
    },
    /** Whether the window as a whole can scroll, and what reaches past its bottom edge if it can. */
    layout() {
      const root = document.scrollingElement ?? document.documentElement;
      const overflow = root.scrollHeight - root.clientHeight;
      const beyond = [];
      if (overflow > 0) {
        // Positioned boxes escape the panels' clipping when their containing block is outside the panel.
        for (const element of document.querySelectorAll("body *")) {
          const rect = element.getBoundingClientRect();
          const position = getComputedStyle(element).position;
          if ((position === "absolute" || position === "fixed") && rect.bottom + root.scrollTop > root.clientHeight + 1) {
            beyond.push(`${describe(element)} class="${element.getAttribute("class") ?? ""}" in ${describe(element.parentElement)} "${norm(element.parentElement?.textContent).slice(0, 40)}" bottom=${Math.round(rect.bottom + root.scrollTop)}`);
          }
        }
      }
      return { overflow, scrollTop: root.scrollTop, beyond: beyond.slice(0, 8) };
    },
    /** Sets a list, date or text box the way the browser does when a person picks a value. */
    setValue(spec, value) {
      const element = find(spec);
      if (!element) return { ok: false, why: "not found" };
      if (element.disabled) return { ok: false, why: "disabled" };
      const prototype =
        element instanceof HTMLSelectElement ? HTMLSelectElement.prototype : element instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      const setter = Object.getOwnPropertyDescriptor(prototype, "value")?.set;
      if (!setter) return { ok: false, why: "no value setter" };
      element.focus({ preventScroll: true });
      setter.call(element, value);
      element.dispatchEvent(new Event("input", { bubbles: true }));
      element.dispatchEvent(new Event("change", { bubbles: true }));
      return { ok: true };
    },
    ready() {
      const header = norm(document.querySelector("header")?.textContent);
      if (/ExifTool \d/.test(header)) return { exiftool: header.includes("see warning") ? "warning" : "ready", header };
      return { exiftool: header.includes("Checking media engine") ? "checking" : "other", header };
    },
    theme() {
      const toggle = document.querySelector('header button[aria-label^="Switch to"]');
      return { dark: document.documentElement.classList.contains("dark"), label: toggle?.getAttribute("aria-label") ?? null };
    },
    sidebar() {
      // Each entry is the button that selects the file; the other button of the row removes it.
      return [...document.querySelectorAll('aside[aria-label="Files"] li > button:not([aria-label])')].map((button) => {
        const spans = button.querySelectorAll("span > span");
        return {
          name: norm(spans[0]?.textContent),
          title: spans[0]?.getAttribute("title") ?? "",
          route: norm(spans[1]?.textContent),
          highlighted: Boolean(spans[0]?.classList.contains("text-warning")),
        };
      });
    },
    /** Notices about refused files, outside the inspector. */
    notices() {
      return [...document.querySelectorAll('[role="status"]')]
        .filter((element) => !element.closest('section[aria-label="Inspector"]') && !element.closest("header") && element.querySelector("button"))
        .map((element) => norm(element.textContent));
    },
    inspector() {
      const section = inspectorSection();
      if (!section) return null;
      const statuses = [...section.querySelectorAll('[role="status"]')].map((element) => norm(element.textContent));
      const failed = [...section.querySelectorAll('[role="alert"]')]
        .filter((element) => [...element.querySelectorAll("button")].some((button) => /^(Try again|Download the file and read it)$/.test(norm(button.textContent))))
        .map((element) => norm(element.textContent));
      return {
        header: norm(section.querySelector("header h1")?.textContent),
        info: norm(section.querySelector("header p")?.textContent),
        tabs: [...section.querySelectorAll('[role="tab"]')].map((tab) => ({ label: norm(tab.firstChild?.textContent), selected: tab.getAttribute("aria-selected") === "true" })),
        reading: statuses.some((text) => text.startsWith("Reading ") || text.startsWith("Identifying")),
        failed,
        text: panel()?.innerText ?? "",
      };
    },
    /** The save area: the last result or refusal, and the button that prepares a change. */
    flow() {
      const section = inspectorSection();
      if (!section) return { saved: null, failed: null, answer: null, reviewButton: null, preparing: false };
      const statuses = [...section.querySelectorAll('[role="status"]')];
      const saved = statuses.find((element) => norm(element.querySelector("p")?.textContent) === "Saved");
      const failed = [...section.querySelectorAll('[role="alert"]')].find((element) => element.querySelector('button[aria-label="Dismiss"]'));
      const answer = failed ? [...failed.querySelectorAll("button")].find((button) => button.getAttribute("aria-label") !== "Dismiss") : null;
      const review = [...section.querySelectorAll("button")].find((button) => norm(button.textContent).startsWith("Review changes"));
      return {
        saved: saved ? norm(saved.querySelectorAll("p")[1]?.textContent) : null,
        failed: failed ? norm(failed.querySelector("p")?.textContent) : null,
        answer: answer ? norm(answer.textContent) : null,
        reviewButton: review ? { text: norm(review.textContent), disabled: review.disabled, title: review.getAttribute("title") } : null,
        preparing: statuses.some((element) => norm(element.textContent).startsWith("Preparing and checking")),
      };
    },
    /** The open review dialog, as its rows and buttons read. */
    review() {
      const dialog = document.querySelector('dialog[open][aria-labelledby="review-title"]');
      if (!dialog) return null;
      const rows = [...dialog.querySelectorAll("tbody tr")].map((row) => {
        const cells = row.querySelectorAll("td");
        return {
          section: norm(row.closest("section")?.querySelector("h3")?.textContent),
          name: norm(row.querySelector("th")?.textContent),
          before: norm(cells[0]?.textContent),
          after: norm(cells[2]?.textContent),
        };
      });
      return {
        title: norm(dialog.querySelector("#review-title")?.textContent),
        file: norm(dialog.querySelector("header p")?.textContent),
        rows,
        buttons: [...dialog.querySelectorAll("footer button")].map((button) => ({ text: norm(button.textContent), disabled: button.disabled })),
        alert: norm(dialog.querySelector('[role="alert"]')?.textContent) || null,
        text: dialog.innerText,
        // How far the dialog itself (not its list of changes) scrolls, and the positioned boxes past its edge.
        overflow: dialog.scrollHeight - dialog.clientHeight,
        beyond: [...dialog.querySelectorAll("*")]
          .filter((element) => ["absolute", "fixed"].includes(getComputedStyle(element).position) && element.getBoundingClientRect().bottom > dialog.getBoundingClientRect().bottom + 1)
          .slice(0, 4)
          .map((element) => `${describe(element)} class="${element.getAttribute("class") ?? ""}" in ${describe(element.parentElement)}`),
      };
    },
    tagStatus() {
      const box = panel();
      if (!box) return { status: null, rows: 0 };
      const status = [...box.querySelectorAll('[role="status"]')].map((element) => norm(element.textContent)).find((text) => / tags$/.test(text)) ?? null;
      return { status, rows: box.querySelectorAll('[role="table"][aria-label="All tags"] [role="row"]').length };
    },
    tagDetails() {
      return norm(panel()?.querySelector('[aria-live="polite"]')?.textContent) || null;
    },
    /** What the date editor said after "Set these dates", and whether it was a success. */
    dateMessage() {
      const box = panel();
      const status = box ? [...box.querySelectorAll('[role="status"]')].find((element) => element.classList.contains("text-success") || element.classList.contains("text-warning")) : null;
      return status ? { ok: status.classList.contains("text-success"), text: norm(status.textContent) } : null;
    },
    /** What could run or reorder text: dangerous elements and attributes, scripts, CSP violations, raw RLO. */
    scan(all) {
      const bad = [];
      for (const element of document.querySelectorAll("*")) for (const reason of dangers(element)) if (!reason.startsWith("script element")) bad.push(reason);
      let rawRlo = 0;
      if ((document.body?.innerText ?? "").includes(rlo)) rawRlo++;
      for (const element of document.querySelectorAll("*")) for (const attribute of element.attributes) if (attribute.value.includes(rlo)) rawRlo++;
      for (const element of document.querySelectorAll("input, textarea")) if (element.value.includes(rlo)) rawRlo++;
      const violations = all ? [...seen.violations] : seen.violations.slice(seen.read.violations);
      const suspicious = all ? [...seen.suspicious] : seen.suspicious.slice(seen.read.suspicious);
      if (!all) seen.read = { violations: seen.violations.length, suspicious: seen.suspicious.length };
      return {
        bad,
        scripts: [...document.scripts].map((script) => script.src || `inline script (${script.textContent.length} characters)`),
        xss: typeof window.__xss,
        violations,
        suspicious,
        rawRlo,
      };
    },
  };
  return "installed";
}

// ---------------------------------------------------------------------------------------------------
// DevTools protocol
// ---------------------------------------------------------------------------------------------------

class Cdp {
  static async connect(port) {
    const deadline = Date.now() + 60000;
    for (;;) {
      try {
        const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
        const page = targets.find((target) => target.type === "page" && target.url.startsWith("http://tauri.localhost"));
        if (page) {
          const socket = new WebSocket(page.webSocketDebuggerUrl);
          await new Promise((resolve, reject) => {
            socket.onopen = resolve;
            socket.onerror = () => reject(new Error("could not connect to the page"));
          });
          return new Cdp(socket);
        }
      } catch (error) {
        if (Date.now() > deadline) throw error;
      }
      if (Date.now() > deadline) throw new Error("no MetaForge page appeared on the debugging port");
      await sleep(500);
    }
  }

  constructor(socket) {
    this.socket = socket;
    this.nextId = 1;
    this.pending = new Map();
    this.events = [];
    this.closed = false;
    socket.onmessage = (incoming) => {
      const data = JSON.parse(incoming.data);
      if (data.id !== undefined) {
        const waiter = this.pending.get(data.id);
        this.pending.delete(data.id);
        waiter?.(data);
      } else if (data.method) {
        this.events.push(data);
      }
    };
    socket.onclose = () => {
      this.closed = true;
      for (const waiter of this.pending.values()) waiter({ error: { message: "the page connection closed" } });
      this.pending.clear();
    };
  }

  send(method, params = {}, timeout = 30000) {
    if (this.closed) return Promise.reject(new Error("the page connection is closed"));
    return new Promise((resolve, reject) => {
      const id = this.nextId++;
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`${method} got no answer within ${timeout} ms`));
      }, timeout);
      this.pending.set(id, (data) => {
        clearTimeout(timer);
        if (data.error) reject(new Error(`${method}: ${data.error.message}`));
        else resolve(data.result);
      });
      this.socket.send(JSON.stringify({ id, method, params }));
    });
  }

  /** Runs an expression in the page under its own CSP (DevTools would otherwise let eval through). */
  async evaluate(expression, timeout) {
    const result = await this.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true, allowUnsafeEvalBlockedByCSP: false }, timeout);
    if (result.exceptionDetails) throw new Error(`the page threw: ${result.exceptionDetails.exception?.description ?? result.exceptionDetails.text}`);
    return result.result.value;
  }

  close() {
    this.socket.close();
  }
}

const describe = (spec) => `${spec.kind} "${printable(spec.text ?? "")}"`;

/** The app as a person uses it: clicks, typing and choices, plus the Windows dialogs through the helper. */
class App {
  constructor(cdp, pid, work) {
    this.cdp = cdp;
    this.pid = pid;
    this.work = work;
    this.files = join(work, "files");
    this.tools = join(work, "tools");
    this.out = join(work, "out");
    this.dialogs = 0;
    this.baseline = null;
    /** The file last chosen in the list, and the clicks after which the window itself had scrolled. */
    this.current = "";
    this.windowShifts = [];
    /** Files on which the window as a whole could scroll, and review dialogs that scrolled themselves. */
    this.overflows = [];
    this.dialogOverflows = [];
  }

  call(name, ...values) {
    return this.cdp.evaluate(`window.__e2e.${name}(${values.map((value) => JSON.stringify(value)).join(", ")})`);
  }

  async waitFor(what, poll, timeout = 30000) {
    const deadline = Date.now() + timeout;
    for (;;) {
      const value = await poll();
      if (value) return value;
      if (Date.now() > deadline) throw new Error(`timed out after ${timeout / 1000} s waiting for ${what}`);
      await sleep(200);
    }
  }

  /** A real mouse click in the middle of the element, once it is shown, enabled and not covered. */
  async click(spec, timeout = 20000) {
    let target = null;
    try {
      await this.waitFor(`${describe(spec)} to be clickable`, async () => {
        target = await this.call("target", spec);
        return target.found && target.reachable && !target.disabled;
      }, timeout);
    } catch (error) {
      throw new Error(`${message(error)} (last seen: ${JSON.stringify(target)})`, { cause: error });
    }
    const { x, y } = target;
    await this.cdp.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
    await this.cdp.send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", buttons: 1, clickCount: 1 });
    await this.cdp.send("Input.dispatchMouseEvent", { type: "mouseReleased", x, y, button: "left", buttons: 0, clickCount: 1 });
    await sleep(150);
    // Only the app's panels should scroll. When a click scrolled the window itself, the app has moved out
    // of view: that is recorded (and checked at the end), and the window is put back as a person would
    // scroll it back, so the next steps see the app where it belongs.
    const shift = await this.cdp.evaluate("(document.scrollingElement ?? document.documentElement).scrollTop");
    if (shift > 0) {
      this.windowShifts.push(`${describe(spec)} with ${printable(this.current)} selected moved the window up by ${Math.round(shift)} px`);
      // The first time, a picture of what a person would then see.
      if (this.windowShifts.length === 1) await saveScreenshot(this, "window-shifted.png");
      await this.cdp.evaluate("(document.scrollingElement ?? document.documentElement).scrollTop = 0");
    }
  }

  /** Clicks into a box and types, replacing what it held. */
  async type(spec, text) {
    await this.click(spec);
    if (!(await this.call("prepareTyping", spec))) throw new Error(`${describe(spec)} did not take the focus`);
    await this.cdp.send("Input.insertText", { text });
    await this.waitFor(`${describe(spec)} to hold the typed text`, async () => (await this.call("valueOf", spec)) === text, 5000);
  }

  /** Picks a value in a list, or a date and time. */
  async set(spec, value) {
    await this.waitFor(`${describe(spec)} to be shown`, async () => (await this.call("target", spec)).found, 20000);
    const result = await this.call("setValue", spec, value);
    if (!result.ok) throw new Error(`could not set ${describe(spec)}: ${result.why}`);
    await this.waitFor(`${describe(spec)} to keep the value`, async () => (await this.call("valueOf", spec)) === value, 5000);
  }

  /** Reads app state through one of its own commands (only for checks, never to change what is tested). */
  async invoke(command, values = {}) {
    const outcome = await this.cdp.evaluate(
      `window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${JSON.stringify(values)}).then((value) => ({ value }), (error) => ({ error: JSON.stringify(error) }))`,
    );
    if ("error" in outcome) throw new Error(`${command} was refused: ${outcome.error}`);
    return outcome.value;
  }

  /**
   * Starts the helper that answers the next Windows file dialog. Start it before the click that opens the
   * dialog; `done` says what it did.
   */
  dialog(action, title, spec) {
    const argv = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", HELPER, "-Action", action, "-ProcessId", String(this.pid), "-Title", title];
    if (spec) {
      const specFile = join(this.tools, `dialog-${++this.dialogs}.json`);
      writeFileSync(specFile, JSON.stringify(spec), "utf8");
      argv.push("-SpecFile", specFile);
    }
    const child = spawn(POWERSHELL, argv, { windowsHide: true });
    let output = "";
    child.stdout.on("data", (chunk) => (output += chunk));
    child.stderr.on("data", (chunk) => (output += chunk));
    const timer = setTimeout(() => child.kill(), 150000);
    const done = new Promise((resolve) => {
      child.on("error", (error) => resolve({ ok: false, output: `the dialog helper did not start: ${error.message}` }));
      child.on("close", (code) => resolve({ ok: code === 0 && output.trim().startsWith("OK"), output: output.trim() || `exit code ${code}` }));
    }).finally(() => clearTimeout(timer));
    return { done, stop: () => child.kill() };
  }

  mark() {
    return this.cdp.events.length;
  }

  /** Exceptions, console errors and browser errors since `mark`. */
  problemsSince(mark) {
    const problems = [];
    for (const event of this.cdp.events.slice(mark)) {
      const { method, params } = event;
      if (method === "Runtime.exceptionThrown") problems.push(`exception: ${params.exceptionDetails.exception?.description ?? params.exceptionDetails.text}`);
      else if (method === "Log.entryAdded" && params.entry.level === "error") problems.push(`browser error: ${params.entry.text} ${params.entry.url ?? ""}`.trim());
      else if (method === "Runtime.consoleAPICalled" && (params.type === "error" || params.type === "assert"))
        problems.push(`console.${params.type}: ${params.args.map((argument) => argument.value ?? argument.description ?? "").join(" ")}`);
    }
    return problems;
  }
}

// ---------------------------------------------------------------------------------------------------
// Steps shared by the flows
// ---------------------------------------------------------------------------------------------------

const listDir = (folder) => readdirSync(folder).sort();
const added = (before, after) => after.filter((name) => !before.includes(name));
/** The name Save a copy gives: "report.pdf" becomes "report_clean.pdf", then "report_clean_2.pdf". */
function cleanName(name, number = 1) {
  const extension = extname(name);
  return `${name.slice(0, name.length - extension.length)}_clean${number > 1 ? `_${number}` : ""}${extension}`;
}
const toggleLabel = (theme) => (theme === "dark" ? "Switch to light theme" : "Switch to dark theme");

function pngInfo(path) {
  const bytes = readFileSync(path);
  const signature = bytes.subarray(0, 8).equals(Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
  return { signature, width: signature ? bytes.readUInt32BE(16) : 0, height: signature ? bytes.readUInt32BE(20) : 0, bytes: bytes.length };
}

/** Runs one flow; if it stops part-way, records why and puts the app back in a usable state. */
async function step(app, name, body) {
  try {
    await body();
  } catch (error) {
    check(`${name}: runs to the end`, false, message(error));
    await recover(app);
  }
}

async function recover(app) {
  try {
    for (let attempt = 0; attempt < 10; attempt++) {
      const review = await app.call("review");
      if (!review) break;
      if (review.buttons.some((button) => button.text === "Cancel" && !button.disabled)) await app.click({ kind: "button", text: "Cancel" });
      else await sleep(1000);
    }
    const flow = await app.call("flow");
    if (flow.failed !== null || flow.saved !== null) await app.click({ kind: "aria", text: "Dismiss" }, 3000);
  } catch {
    // Best effort: the next step reports what is still wrong.
  }
}

async function selectFile(app, fixture) {
  const name = visibleText(fixture.name);
  app.current = name;
  await app.click({ kind: "file", text: name });
  return app.waitFor(`${printable(fixture.name)} to be read`, async () => {
    const state = await app.call("inspector");
    return state && state.header === name && !state.reading && (state.tabs.length > 0 || state.failed.length > 0) ? state : null;
  }, 90000);
}

async function openTab(app, tab) {
  await app.click({ kind: "tab", text: tab });
  return app.waitFor(`the ${tab} tab`, async () => {
    const state = await app.call("inspector");
    return state && state.tabs.some((item) => item.label === tab && item.selected) && !state.reading ? state : null;
  }, 60000);
}

/** Clicks "Review changes" and waits for the review dialog, or for the refusal shown instead. */
async function openReview(app, action) {
  await app.click({ kind: "button", text: `Review changes: ${action}` });
  return app.waitFor(`the review of "${action}"`, async () => {
    const review = await app.call("review");
    if (review) return { review };
    const flow = await app.call("flow");
    return flow.failed ? { failed: flow.failed, answer: flow.answer } : null;
  }, 120000);
}

/** Clicks the review dialog's save button and waits for the result. */
async function saveReview(app, buttonText) {
  await app.click({ kind: "button", text: buttonText });
  return app.waitFor("the save to finish", async () => {
    const flow = await app.call("flow");
    if (flow.saved !== null) return { saved: flow.saved };
    const review = await app.call("review");
    if (review?.alert) return { error: review.alert };
    if (flow.failed) return { error: flow.failed };
    return null;
  }, 120000);
}

function reviewRows(review) {
  return review.rows.map((row) => `${row.section} / ${row.name}: ${row.before.slice(0, 60)} -> ${row.after.slice(0, 60)}`);
}

async function saveScreenshot(app, fileName) {
  const shot = await app.cdp.send("Page.captureScreenshot", { format: "png" });
  const path = join(app.out, fileName);
  writeFileSync(path, Buffer.from(shot.data, "base64"));
  return pngInfo(path);
}

async function screenshot(app, fileName, label) {
  const info = await saveScreenshot(app, fileName);
  check(`${label}: a screenshot is saved (out/${fileName})`, info.signature && info.width > 300 && info.height > 300 && info.bytes > 20000, info);
}

/** The page after a step: the payload did not run, made no element or attribute, and no RLO is left raw. */
async function safety(app, label) {
  const scan = await app.call("scan");
  check(`${label}: the payload did not run`, scan.xss === "undefined" && scan.violations.length === 0, { xss: scan.xss, violations: scan.violations });
  const newScripts = scan.scripts.filter((script) => !app.baseline.scripts.includes(script));
  check(`${label}: no element or attribute came from the payload`, scan.bad.length === 0 && scan.suspicious.length === 0 && newScripts.length === 0, {
    bad: scan.bad,
    suspicious: scan.suspicious,
    newScripts,
  });
  check(`${label}: no raw right-to-left override on the page`, scan.rawRlo === 0, `${scan.rawRlo} places hold one`);
}

function noProblems(app, label, mark) {
  const problems = app.problemsSince(mark);
  check(`${label}: no script errors or exceptions`, problems.length === 0, problems);
}

async function startUp(app, label) {
  await app.cdp.send("Runtime.enable");
  await app.cdp.send("Log.enable");
  await app.cdp.send("Emulation.setFocusEmulationEnabled", { enabled: true }).catch(() => undefined);
  await app.waitFor("the window's page to load", async () => app.cdp.evaluate(`document.readyState === "complete" && document.querySelector("header") !== null`).catch(() => false), 60000);
  await app.cdp.evaluate(`(${pageLibrary.toString()})()`);
  const ready = await app.waitFor("the media engine check", async () => {
    const state = await app.call("ready");
    return state.exiftool === "checking" ? null : state;
  }, 60000);
  check(`${label}: the app starts and the bundled ExifTool answers`, ready.exiftool === "ready", ready);
  app.baseline = await app.call("scan");
  check(`${label}: the page starts without inline scripts or handlers`, app.baseline.bad.length === 0 && app.baseline.scripts.every((script) => !script.startsWith("inline")) && app.baseline.xss === "undefined", app.baseline);
  await sleep(1000);
  noProblems(app, `${label} start`, 0);
}

// ---------------------------------------------------------------------------------------------------
// The main phase
// ---------------------------------------------------------------------------------------------------

async function addFiles(app, manifest) {
  const names = manifest.map((fixture) => fixture.name);
  const helper = app.dialog("open", OPEN_TITLE, { folder: app.files, names });
  try {
    await app.click({ kind: "button", text: "Open files" });
  } catch (error) {
    helper.stop();
    throw error;
  }
  const outcome = await helper.done;
  check("Open dialog: the Windows Open dialog takes the ten fixtures", outcome.ok, outcome.output);
  const entries = await app.waitFor("the files to be listed and identified", async () => {
    const list = await app.call("sidebar");
    return list.length === names.length && list.every((entry) => !entry.route.startsWith("Identifying")) ? list : null;
  }, 60000);
  const missing = manifest.filter((fixture) => !entries.some((entry) => entry.name === visibleText(fixture.name))).map((fixture) => fixture.name);
  check("File list: every fixture is listed by its name, as text", missing.length === 0, { missing, listed: entries.map((entry) => entry.name) });
  const pdf = entries.find((entry) => entry.name === visibleText(manifest.find((fixture) => fixture.key === "pdf").name));
  check(`File list: a right-to-left override in a name is shown as ${RLO_MARK} and highlighted`, pdf?.name.includes(RLO_MARK) && pdf.highlighted, pdf);
  const wrong = manifest
    .map((fixture) => ({ name: fixture.name, expected: ROUTES[fixture.kind], shown: entries.find((entry) => entry.name === visibleText(fixture.name))?.route.split(` ${MIDDLE_DOT} `)[0] }))
    .filter((item) => item.shown !== item.expected);
  check("File list: each file is identified by its content", wrong.length === 0, wrong);
  const notices = await app.call("notices");
  check("File list: no file is refused", notices.length === 0, notices);
  await safety(app, "File list");
}

const TAB_MARKERS = {
  "Overview & Privacy": (fixture) => (fixture.kind === "pdf" ? "Document information (/Info)" : "What it reveals"),
  Timestamps: () => "On this computer",
  "All tags": () => " tags",
};

async function inspectFile(app, fixture) {
  const label = LABELS[fixture.key];
  const mark = app.mark();
  const first = await selectFile(app, fixture);
  check(`${label}: is read without an error`, first.failed.length === 0, first.failed);
  await layoutNote(app, label);
  const expected = fixture.kind === "pdf" || fixture.kind === "office" ? ["Overview & Privacy", "Timestamps"] : ["Overview & Privacy", "Timestamps", "All tags"];
  const tabs = first.tabs.map((tab) => tab.label);
  check(`${label}: has the tabs ${expected.join(", ")}`, tabs.join("|") === expected.join("|"), tabs);
  const texts = [];
  for (const tab of expected) {
    const state = await openTab(app, tab);
    let text = state.text;
    if (tab === "All tags") {
      await app.type({ kind: "field", text: "Search tags and values" }, PAYLOAD_TRACE);
      const found = await app.waitFor("the tag search", async () => {
        const status = await app.call("tagStatus");
        return status.status && /^\d+ of \d+ tags$/.test(status.status) ? status : null;
      }, 10000);
      if (found.rows > 0) {
        await app.click({ kind: "row" });
        await app.waitFor("the tag's details", async () => app.call("tagDetails"), 5000);
      }
      check(`${label}: the All tags search finds the tags that hold the payload`, found.rows > 0, found);
      text = (await app.call("inspector")).text;
    }
    const marker = TAB_MARKERS[tab](fixture);
    check(`${label}: the ${tab} tab renders`, state.failed.length === 0 && text.toLowerCase().includes(marker.toLowerCase()), { failed: state.failed, marker, text: text.slice(0, 300) });
    texts.push(text);
  }
  const all = texts.join("\n");
  check(`${label}: the payload is shown as text`, all.includes(PAYLOAD_TEXT), all.slice(0, 600));
  if (fixture.key === "wav") {
    // RIFF INFO text has no declared character set; ExifTool reads it as Latin-1, so the UTF-8 override
    // arrives as three ordinary characters. Its line break must still be shown as a marker.
    check(`${label}: the line break in a value is shown as <U+000A>`, all.includes("<U+000A>"), all.slice(0, 600));
  } else {
    check(`${label}: a whole payload value is shown, its hidden characters as markers like ${RLO_MARK}`, FULL_VALUES.some((value) => all.includes(value)), all.slice(0, 600));
  }
  if (fixture.kind === "audio") {
    const flow = await app.call("flow");
    check(`${label}: says it shows the file but does not change it, and offers no change`, texts[0].includes(INSPECT_ONLY) && flow.reviewButton === null, { reviewButton: flow.reviewButton });
  }
  await openTab(app, "Overview & Privacy");
  if (fixture.key === "jpeg") {
    // Scrolled as a person would to read the fields, so the picture shows the payload as it is drawn.
    await app.call("show", { kind: "aria", text: "Fields" });
    await sleep(300);
    await screenshot(app, "jpeg-overview.png", label);
  }
  await safety(app, label);
  noProblems(app, label, mark);
}

/** Remembers when the window as a whole can scroll (only its panels should), and what reaches past its bottom. */
async function layoutNote(app, label) {
  const layout = await app.call("layout");
  if (layout.overflow > 0) app.overflows.push({ label, overflow: layout.overflow, beyond: layout.beyond });
}

/** Remembers when a review dialog scrolls as a whole, besides its list of changes. */
function reviewNote(app, review, label) {
  if (review.overflow > 0) app.dialogOverflows.push({ label, overflow: review.overflow, beyond: review.beyond });
}

/** The layout of the session: only the panels inside scroll, never the window or the review dialog as a whole. */
function layoutNotes(app) {
  const sizes = (items) => items.map((item) => `${item.label} ${item.overflow} px`).join(", ");
  check(
    "Whole session: the window as a whole never could scroll",
    app.overflows.length === 0,
    app.overflows.length > 0 ? `${sizes(app.overflows)}. Past its bottom: ${app.overflows[0].beyond.slice(0, 2).join("; ")}` : undefined,
  );
  check(
    "Whole session: the review dialog never scrolled as a whole, besides its list of changes",
    app.dialogOverflows.length === 0,
    app.dialogOverflows.length > 0 ? `${sizes(app.dialogOverflows)}. Past its bottom: ${app.dialogOverflows[0].beyond.slice(0, 2).join("; ")}` : undefined,
  );
}

async function pdfStrip(app, fixture) {
  const mark = app.mark();
  await selectFile(app, fixture);
  await app.click({ kind: "label", text: "Strip metadata" });
  await app.click({ kind: "label", text: "Save a copy" });
  const before = listDir(app.files);
  const outcome = await openReview(app, "Strip metadata");
  if (!outcome.review) throw new Error(`the strip was refused: ${outcome.failed}`);
  reviewNote(app, outcome.review, "PDF strip");
  const author = outcome.review.rows.find((row) => row.name === "Author");
  check("PDF strip: the review lists Author as removed, its old value as text", author?.after === "Removed" && author.before.includes(PAYLOAD_TEXT), reviewRows(outcome.review));
  check(`PDF strip: the review names the file with ${RLO_MARK}`, outcome.review.file === visibleText(fixture.name), outcome.review.file);
  await screenshot(app, "pdf-review.png", "PDF strip");
  await safety(app, "PDF strip review");
  const result = await saveReview(app, "Save the copy");
  if (!result.saved) throw new Error(`the copy was not saved: ${result.error}`);
  const expected = cleanName(fixture.name);
  const created = added(before, listDir(app.files));
  check("PDF strip: the copy is saved beside the original, with _clean added to its name", created.length === 1 && created[0] === expected && result.saved.endsWith(visibleText(expected)), {
    created,
    shown: result.saved,
  });
  const copy = join(app.files, expected);
  if (!existsSync(copy)) return;
  const structure = qpdf(copy, ["--check"], app.tools);
  check("PDF strip: qpdf --check passes on the copy", structure.status === 0, structure.output.slice(-400));
  const tags = readTags(copy, app.tools);
  check("PDF strip: ExifTool finds no payload and no Author in the copy", tagsHolding(tags, PAYLOAD_TRACE).length === 0 && !("PDF:Author" in tags), tagsHolding(tags, PAYLOAD_TRACE));
  const control = qpdf(fixture.path, ["--json"], app.tools);
  const json = qpdf(copy, ["--json"], app.tools);
  check(
    "PDF strip: qpdf --json finds the payload in the original but in no object of the copy",
    control.output.includes(PAYLOAD_TRACE) && json.status === 0 && !json.output.includes(PAYLOAD_TRACE) && !json.output.includes("Alex Mercer"),
    { originalHasPayload: control.output.includes(PAYLOAD_TRACE), status: json.status },
  );
  check("PDF strip: the original is unchanged", sha256(fixture.path) === fixture.sha256);
  await safety(app, "PDF strip");
  noProblems(app, "PDF strip", mark);
}

async function pdfEditSaveAs(app, fixture) {
  const mark = app.mark();
  await app.click({ kind: "label", text: "Edit document information" });
  await app.set({ kind: "select", text: "Title" }, "set");
  await app.type({ kind: "field", text: "New title" }, NEW_PDF_TITLE);
  await app.click({ kind: "label", text: SAVE_AS });
  const outcome = await openReview(app, "Edit document information");
  if (!outcome.review) throw new Error(`the edit was refused: ${outcome.failed}`);
  const title = outcome.review.rows.find((row) => row.name === "Title");
  check("PDF edit: the review shows the new title replacing the old one", title?.after === NEW_PDF_TITLE && title.before.includes(PAYLOAD_TEXT), reviewRows(outcome.review));
  const target = join(app.files, "edited title.pdf");
  const before = listDir(app.files);
  const helper = app.dialog("save", "Save the changed PDF as", { path: target });
  let result;
  try {
    result = await saveReview(app, SAVE_AS);
  } finally {
    const answered = await helper.done;
    check("PDF edit: the Windows Save As dialog takes the new name", answered.ok, answered.output);
  }
  if (!result.saved) throw new Error(`the file was not saved: ${result.error}`);
  const created = added(before, listDir(app.files));
  check("PDF edit: the file is saved under the name chosen in Save As", created.length === 1 && created[0] === "edited title.pdf" && result.saved.endsWith("edited title.pdf"), {
    created,
    shown: result.saved,
  });
  if (!existsSync(target)) return;
  const tags = readTags(target, app.tools);
  check("PDF edit: the saved file has the new title", tags["PDF:Title"] === NEW_PDF_TITLE, { title: tags["PDF:Title"], xmpTitle: tags["XMP-dc:Title"] });
  const structure = qpdf(target, ["--check"], app.tools);
  check("PDF edit: qpdf --check passes on the saved file", structure.status === 0, structure.output.slice(-400));
  check("PDF edit: the original is unchanged", sha256(fixture.path) === fixture.sha256);
  noProblems(app, "PDF edit", mark);
}

async function pdfSaveAsCancelled(app) {
  const mark = app.mark();
  const before = listDir(app.files);
  const outcome = await openReview(app, "Edit document information");
  if (!outcome.review) throw new Error(`the edit was refused: ${outcome.failed}`);
  const helper = app.dialog("cancel", "Save the changed PDF as");
  try {
    await app.click({ kind: "button", text: SAVE_AS });
  } catch (error) {
    helper.stop();
    throw error;
  }
  const answered = await helper.done;
  check("PDF save as cancelled: the Windows Save As dialog is cancelled", answered.ok, answered.output);
  const back = await app.waitFor("the review to offer saving again", async () => {
    const review = await app.call("review");
    return review?.buttons.some((button) => button.text === SAVE_AS && !button.disabled) ? review : null;
  }, 30000).catch(() => null);
  check("PDF save as cancelled: the change stays prepared and the review still offers Save as", back !== null && back.alert === null, back ?? (await app.call("flow")));
  check("PDF save as cancelled: nothing is saved", added(before, listDir(app.files)).length === 0, added(before, listDir(app.files)));
  if (back) {
    await app.click({ kind: "button", text: "Cancel" });
    await app.waitFor("the review to close", async () => (await app.call("review")) === null, 10000);
    const flow = await app.call("flow");
    check("PDF save as cancelled: Cancel in the review drops the change and it can be reviewed again", flow.reviewButton?.disabled === false && flow.saved === null, flow);
  }
  noProblems(app, "PDF save as cancelled", mark);
}

async function wordClean(app, fixture) {
  const mark = app.mark();
  await selectFile(app, fixture);
  await app.click({ kind: "label", text: "Corporate Clean" });
  const before = listDir(app.files);
  const outcome = await openReview(app, "Corporate Clean");
  if (!outcome.review) throw new Error(`Corporate Clean was refused: ${outcome.failed}`);
  reviewNote(app, outcome.review, "Word clean");
  check(
    "Word clean: the review lists the author as removed, its old value as text",
    outcome.review.rows.some((row) => row.after === "Removed" && row.before.includes("Alex Mercer") && row.before.includes(PAYLOAD_TEXT)),
    reviewRows(outcome.review),
  );
  await safety(app, "Word clean review");
  const result = await saveReview(app, "Save the copy");
  if (!result.saved) throw new Error(`the copy was not saved: ${result.error}`);
  const expected = cleanName(fixture.name);
  const created = added(before, listDir(app.files));
  check("Word clean: the copy is saved beside the original", created.length === 1 && created[0] === expected, { created, shown: result.saved });
  if (!existsSync(join(app.files, expected))) return;
  const parts = readZip(readFileSync(join(app.files, expected)));
  const leaks = parts.filter((part) => OFFICE_PEOPLE.some((name) => part.data.toString("utf8").includes(name))).map((part) => part.name);
  check("Word clean: the copy keeps no author, last editor, company, manager, custom property or comment author", leaks.length === 0, leaks);
  const core = parts.find((part) => part.name === "docProps/core.xml")?.data.toString("utf8") ?? "";
  check("Word clean: the copy's core properties name no creator or last editor", !/<dc:creator>[^<]/.test(core) && !/<cp:lastModifiedBy>[^<]/.test(core), core.slice(0, 600));
  check("Word clean: the original is unchanged", sha256(fixture.path) === fixture.sha256);
  noProblems(app, "Word clean", mark);
}

async function wordTracked(app, fixture) {
  const mark = app.mark();
  await selectFile(app, fixture);
  const before = listDir(app.files);
  const first = await openReview(app, "Corporate Clean");
  check("Word tracked changes: the clean-up stops and asks what to do with the tracked changes", first.failed && first.answer === TRACKED_ANSWER, first);
  if (!first.failed || first.answer !== TRACKED_ANSWER) {
    if (first.review) await app.click({ kind: "button", text: "Cancel" });
    return;
  }
  await app.click({ kind: "button", text: TRACKED_ANSWER });
  const second = await app.waitFor("the review after the answer", async () => {
    const review = await app.call("review");
    if (review) return { review };
    const flow = await app.call("flow");
    return flow.failed && !flow.preparing && flow.failed !== first.failed ? { failed: flow.failed } : null;
  }, 120000);
  check("Word tracked changes: answering keeps them anonymised and opens the review", Boolean(second.review), second);
  if (!second.review) return;
  const result = await saveReview(app, "Save the copy");
  if (!result.saved) throw new Error(`the copy was not saved: ${result.error}`);
  const expected = cleanName(fixture.name);
  const created = added(before, listDir(app.files));
  check("Word tracked changes: the copy is saved beside the original", created.length === 1 && created[0] === expected, { created, shown: result.saved });
  if (!existsSync(join(app.files, expected))) return;
  const parts = readZip(readFileSync(join(app.files, expected)));
  const body = parts.find((part) => part.name === "word/document.xml")?.data.toString("utf8") ?? "";
  const authors = [...new Set([...body.matchAll(/w:author="([^"]*)"/g)].map((match) => match[1]))];
  const dates = (body.match(/\b(w:date|w16du:dateUtc)="/g) ?? []).length;
  const insertions = (body.match(/<w:ins\b/g) ?? []).length;
  const deletions = (body.match(/<w:del\b/g) ?? []).length;
  check('Word tracked changes: the copy keeps the tracked changes, with "Author" as their author and no dates', insertions === 1 && deletions === 1 && authors.join() === "Author" && dates === 0, {
    insertions,
    deletions,
    authors,
    dates,
  });
  const leaks = parts.filter((part) => part.data.toString("utf8").includes("Alex Mercer")).map((part) => part.name);
  check("Word tracked changes: no part of the copy names the original author", leaks.length === 0, leaks);
  noProblems(app, "Word tracked changes", mark);
}

function plantedTags(path, tools) {
  const tags = readTags(path, tools);
  return [...new Set([...Object.keys(tags).filter(PLANTED), ...tagsHolding(tags, PAYLOAD_TRACE)])];
}

async function pictureStrip(app, fixture) {
  const mark = app.mark();
  await selectFile(app, fixture);
  const planted = plantedTags(fixture.path, app.tools);
  await app.click({ kind: "label", text: "Strip metadata" });
  await app.click({ kind: "label", text: "Save a copy" });
  const before = listDir(app.files);
  const outcome = await openReview(app, "Strip metadata");
  if (!outcome.review) throw new Error(`the strip was refused: ${outcome.failed}`);
  check("JPEG strip: the review lists the planted values as removed, as text", outcome.review.rows.some((row) => row.after === "Removed" && row.before.includes(PAYLOAD_TEXT)), reviewRows(outcome.review));
  await safety(app, "JPEG strip review");
  const result = await saveReview(app, "Save the copy");
  if (!result.saved) throw new Error(`the copy was not saved: ${result.error}`);
  const expected = cleanName(fixture.name);
  const created = added(before, listDir(app.files));
  check("JPEG strip: the copy is saved beside the original", created.length === 1 && created[0] === expected, { created, shown: result.saved });
  if (!existsSync(join(app.files, expected))) return;
  const tags = readTags(join(app.files, expected), app.tools);
  const left = planted.filter((key) => key in tags);
  check(`JPEG strip: the copy has none of the ${planted.length} planted tags`, planted.length > 20 && left.length === 0 && tagsHolding(tags, PAYLOAD_TRACE).length === 0, { left, planted: planted.length });
  check("JPEG strip: the original is unchanged", sha256(fixture.path) === fixture.sha256);
  noProblems(app, "JPEG strip", mark);
}

async function pictureEdit(app, fixture) {
  const mark = app.mark();
  await app.click({ kind: "label", text: "Edit fields" });
  await app.set({ kind: "select", text: "Title" }, "set");
  await app.type({ kind: "field", text: "New title" }, NEW_PICTURE_TITLE);
  await app.click({ kind: "label", text: "Save a copy" });
  const before = listDir(app.files);
  const outcome = await openReview(app, "Edit fields");
  if (!outcome.review) throw new Error(`the edit was refused: ${outcome.failed}`);
  check("JPEG edit: the review shows the new title", outcome.review.rows.some((row) => row.after === NEW_PICTURE_TITLE), reviewRows(outcome.review));
  const result = await saveReview(app, "Save the copy");
  if (!result.saved) throw new Error(`the copy was not saved: ${result.error}`);
  const expected = cleanName(fixture.name, 2);
  const created = added(before, listDir(app.files));
  check("JPEG edit: the copy is saved beside the original, as the second clean copy", created.length === 1 && created[0] === expected, { created, shown: result.saved });
  if (!existsSync(join(app.files, expected))) return;
  const tags = readTags(join(app.files, expected), app.tools);
  const oldTitle = tagsHolding(tags, "Harbour survey");
  check("JPEG edit: the copy has the new title, and the old title is in no tag", tags["XMP-dc:Title"] === NEW_PICTURE_TITLE && oldTitle.length === 0, {
    xmpTitle: tags["XMP-dc:Title"],
    iptcTitle: tags["IPTC:ObjectName"],
    oldTitle,
  });
  check("JPEG edit: the original is unchanged", sha256(fixture.path) === fixture.sha256);
  noProblems(app, "JPEG edit", mark);
}

async function pictureReplace(app, fixture) {
  const mark = app.mark();
  const planted = plantedTags(fixture.path, app.tools);
  await app.click({ kind: "label", text: "Strip metadata" });
  await app.click({ kind: "label", text: "Replace the original" });
  const before = listDir(app.files);
  const outcome = await openReview(app, "Strip metadata");
  if (!outcome.review) throw new Error(`the strip was refused: ${outcome.failed}`);
  const locked = outcome.review.buttons.find((button) => button.text === "Replace the original");
  check("JPEG replace: the review asks for confirmation, and Replace stays disabled until it is given", locked?.disabled === true && outcome.review.text.includes("cannot be undone"), outcome.review.buttons);
  await app.click({ kind: "checkbox", text: "I understand that the original file will be replaced", prefix: true });
  const unlocked = await app.waitFor("Replace to be enabled", async () => {
    const review = await app.call("review");
    return review?.buttons.some((button) => button.text === "Replace the original" && !button.disabled) ? review : null;
  }, 5000).catch(() => null);
  check("JPEG replace: ticking the confirmation enables Replace", unlocked !== null);
  if (!unlocked) return;
  const result = await saveReview(app, "Replace the original");
  if (!result.saved) throw new Error(`the original was not replaced: ${result.error}`);
  check("JPEG replace: the original is replaced, and no other file is made", sha256(fixture.path) !== fixture.sha256 && added(before, listDir(app.files)).length === 0, added(before, listDir(app.files)));
  const tags = readTags(fixture.path, app.tools);
  const left = planted.filter((key) => key in tags);
  check("JPEG replace: the replaced original has none of the planted tags", left.length === 0 && tagsHolding(tags, PAYLOAD_TRACE).length === 0, left);
  const size = statSync(fixture.path).size;
  const entry = await app.waitFor("the app's entry to show the new file", async () => {
    const list = await app.invoke("list_files");
    return list.find((file) => file.name === fixture.name && file.sizeBytes === size) ?? null;
  }, 15000).catch(() => null);
  const state = entry
    ? await app.waitFor("the replaced file to be read again", async () => {
        const inspector = await app.call("inspector");
        // The header shows the time as the app shows every time: "2026-01-02 03:04:05.1234567 UTC".
        const shown = `${entry.modifiedUtc.replace("T", " ").replace(/Z$/, "")} UTC`;
        return inspector && !inspector.reading && inspector.info.includes(shown) ? inspector : null;
      }, 60000).catch(() => null)
    : null;
  check("JPEG replace: the app's entry and header show the new size and date", entry !== null && state !== null, { entry, info: state?.info });
  check("JPEG replace: the app reads the replaced file again and shows no payload", state !== null && !state.text.includes(PAYLOAD_TEXT) && state.failed.length === 0, state?.text.slice(0, 400));
  await safety(app, "JPEG replace");
  noProblems(app, "JPEG replace", mark);
}

async function videoStrip(app, fixture) {
  const mark = app.mark();
  await selectFile(app, fixture);
  const before = listDir(app.files);
  const outcome = await openReview(app, "Strip container tags");
  if (!outcome.review) throw new Error(`the strip was refused: ${outcome.failed}`);
  check("MP4 strip: the review lists the container tags as removed, as text", outcome.review.rows.some((row) => row.after === "Removed" && row.before.includes(PAYLOAD_TEXT)), reviewRows(outcome.review));
  await safety(app, "MP4 strip review");
  const result = await saveReview(app, "Save the copy");
  if (!result.saved) throw new Error(`the copy was not saved: ${result.error}`);
  const expected = cleanName(fixture.name);
  const created = added(before, listDir(app.files));
  check("MP4 strip: the copy is saved beside the original", created.length === 1 && created[0] === expected, { created, shown: result.saved });
  if (!existsSync(join(app.files, expected))) return;
  const tags = readTags(join(app.files, expected), app.tools);
  const left = Object.keys(tags).filter((key) => /^(ItemList|UserData|XMP-[\w-]+|Keys):/.test(key));
  check("MP4 strip: the copy has no container tags and no payload left", left.length === 0 && tagsHolding(tags, PAYLOAD_TRACE).length === 0, { left, payload: tagsHolding(tags, PAYLOAD_TRACE) });
  check("MP4 strip: the original is unchanged", sha256(fixture.path) === fixture.sha256);
  noProblems(app, "MP4 strip", mark);
}

async function setModifiedDate(app, fixture) {
  const mark = app.mark();
  const confirmation = "The dates were changed.";
  await selectFile(app, fixture);
  await openTab(app, "Timestamps");
  await app.set({ kind: "labelled", text: "New Modified", prefix: true }, CHOSEN_MODIFIED);
  await app.click({ kind: "checkbox", text: "Change the original file's dates.", prefix: true });
  await app.call("watch", confirmation);
  await app.click({ kind: "button", text: "Set these dates" });
  // The date is entered as this computer's local time; the tab shows the file system's dates in UTC.
  const chosen = new Date(CHOSEN_MODIFIED);
  const utc = chosen.toISOString();
  const shownUtc = `${utc.slice(0, 10)} ${utc.slice(11, 19)}`;
  const outcome = await app.waitFor("the tab to show the new Modified date", async () => {
    const said = await app.call("dateMessage");
    if (said && !said.ok) return { error: said.text };
    const current = await app.call("inspector");
    if (current?.failed.length) return { error: current.failed.join(" ") };
    return current && !current.reading && current.tabs.some((tab) => tab.label === "Timestamps" && tab.selected) && current.text.includes(shownUtc) ? { state: current } : null;
  }, 30000).catch((error) => ({ error: message(error) }));
  const actual = statSync(fixture.path).mtime;
  check("Timestamps: the file's modified time is the chosen local time", Math.abs(actual.getTime() - chosen.getTime()) < 1000, { chosen: utc, actual: actual.toISOString() });
  check(`Timestamps: the tab then shows the new Modified time (${shownUtc} UTC)`, outcome.state !== undefined, outcome.error);
  check("Timestamps: the header shows the new modified time", outcome.state?.info.includes(`modified ${shownUtc}.`), outcome.state?.info ?? outcome.error);
  const stays = await app.call("dateMessage");
  const kept = Boolean(stays?.ok && stays.text.startsWith(confirmation));
  const flashed = kept ? true : await app.call("wasShown", confirmation);
  check(
    `Timestamps: "${confirmation}" stays shown after the file is read again`,
    kept,
    `${flashed ? "appeared only for a moment" : "never appeared"}: the tab was drawn anew without it`,
  );
  noProblems(app, "Timestamps", mark);
}

async function switchTheme(app) {
  const preferences = await app.invoke("get_preferences");
  const original = preferences.theme;
  const toggled = original === "dark" ? "light" : "dark";
  const shown = await app.call("theme");
  check("Theme: the shown theme is the saved one", shown.dark === (original === "dark") && shown.label === toggleLabel(original), { saved: original, shown });
  // Written before the switch, so the restart phase can always put the original back.
  const themeFile = join(app.work, "theme.json");
  writeFileSync(themeFile, JSON.stringify({ original, toggled, switched: false }), "utf8");
  await app.click({ kind: "aria", text: toggleLabel(original) });
  const after = await app.waitFor("the theme to switch", async () => {
    const state = await app.call("theme");
    return state.dark === (toggled === "dark") ? state : null;
  }, 10000).catch(() => null);
  check(`Theme: the toggle switches to the ${toggled} theme`, after?.label === toggleLabel(toggled), after);
  writeFileSync(themeFile, JSON.stringify({ original, toggled, switched: after !== null }), "utf8");
  const saved = await app.waitFor("the choice to be saved", async () => (await app.invoke("get_preferences")).theme === toggled, 10000).catch(() => false);
  check("Theme: the choice is saved", saved);
}

async function mainPhase(app) {
  const manifest = JSON.parse(readFileSync(join(app.work, "manifest.json"), "utf8"));
  const fixture = Object.fromEntries(manifest.map((item) => [item.key, item]));
  mkdirSync(app.out, { recursive: true });
  await startUp(app, "Main");
  await step(app, "Open dialog", () => addFiles(app, manifest));
  for (const item of manifest) await step(app, LABELS[item.key], () => inspectFile(app, item));
  await step(app, "PDF strip", () => pdfStrip(app, fixture.pdf));
  await step(app, "PDF edit", () => pdfEditSaveAs(app, fixture.pdf));
  await step(app, "PDF save as cancelled", () => pdfSaveAsCancelled(app));
  await step(app, "Word clean", () => wordClean(app, fixture.docx));
  await step(app, "Word tracked changes", () => wordTracked(app, fixture.tracked));
  await step(app, "JPEG strip", () => pictureStrip(app, fixture.jpeg));
  await step(app, "JPEG edit", () => pictureEdit(app, fixture.jpeg));
  await step(app, "JPEG replace", () => pictureReplace(app, fixture.jpeg));
  await step(app, "MP4 strip", () => videoStrip(app, fixture.mp4));
  await step(app, "Timestamps", () => setModifiedDate(app, fixture.png));
  const session = await app.call("scan", true);
  check("Whole session: the payload never ran", session.xss === "undefined" && session.violations.length === 0, { xss: session.xss, violations: session.violations });
  check("Whole session: no element or attribute ever came from the payload", session.suspicious.length === 0 && session.bad.length === 0, { suspicious: session.suspicious, bad: session.bad });
  noProblems(app, "Whole session", 0);
  await step(app, "Theme", () => switchTheme(app));
  check("Whole session: clicking a control never scrolls the window itself", app.windowShifts.length === 0, [...new Set(app.windowShifts)]);
  layoutNotes(app);
}

// ---------------------------------------------------------------------------------------------------
// The restart phase
// ---------------------------------------------------------------------------------------------------

async function restartPhase(app) {
  await startUp(app, "Restart");
  const themeFile = join(app.work, "theme.json");
  if (!existsSync(themeFile)) {
    check("Restart: the theme chosen before the restart is shown", false, "the main phase did not switch the theme");
    return;
  }
  const { original, toggled, switched } = JSON.parse(readFileSync(themeFile, "utf8"));
  try {
    // When the main phase failed on the switch (already reported there), there is no chosen theme to look for.
    if (!switched) note("Restart: whether the theme is kept was not checked, as the main phase did not switch it");
    const shown = switched ? await app.call("theme") : null;
    if (switched) {
      check("Restart: the theme chosen before the restart is shown", shown.dark === (toggled === "dark") && shown.label === toggleLabel(toggled), { chosen: toggled, shown });
      check("Restart: the saved preference is the chosen theme", (await app.invoke("get_preferences")).theme === toggled);
    }
    if (switched && shown.dark === (toggled === "dark")) {
      await app.click({ kind: "aria", text: toggleLabel(toggled) });
      const back = await app.waitFor("the original theme", async () => {
        const state = await app.call("theme");
        return state.dark === (original === "dark") ? state : null;
      }, 10000).catch(() => null);
      const saved = await app.waitFor("the original theme to be saved", async () => (await app.invoke("get_preferences")).theme === original, 10000).catch(() => false);
      check(`Restart: switching back shows and saves the original ${original} theme`, back !== null && saved, { back, saved });
    }
  } finally {
    // Whatever happened above, leave the owner's theme as it was.
    const preferences = await app.invoke("get_preferences").catch(() => null);
    if (preferences && preferences.theme !== original) {
      await app.invoke("set_theme", { theme: original }).catch(() => undefined);
      console.log(`      (the original ${original} theme was put back directly)`);
    }
  }
  await safety(app, "Restart");
  noProblems(app, "Restart", 0);
}

// ---------------------------------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------------------------------

async function run() {
  if (mode === "fixtures" && args.length === 1) {
    const [work] = args;
    resultsFile = join(work, "results.jsonl");
    const manifest = buildFixtures(work);
    for (const item of manifest) console.log(`      ${printable(item.name)}: ${statSync(item.path).size} bytes, the payload in ${item.payloadTags.length} tags`);
    check("Fixtures: ten files are built, each with the payload where ExifTool reads it", manifest.length === 10 && manifest.every((item) => item.payloadTags.length > 0), manifest.length);
    return;
  }
  if ((mode !== "main" && mode !== "restart") || args.length !== 3) {
    console.log("Usage: node scripts/check-e2e.mjs fixtures <work folder>");
    console.log("       node scripts/check-e2e.mjs main|restart <port> <work folder> <MetaForge process id>");
    process.exit(2);
  }
  const [port, work, pid] = args;
  resultsFile = join(work, "results.jsonl");
  const cdp = await Cdp.connect(Number(port));
  const app = new App(cdp, Number(pid), work);
  try {
    if (mode === "main") await mainPhase(app);
    else await restartPhase(app);
  } finally {
    cdp.close();
  }
}

const watchdog = setTimeout(() => {
  check(`${mode}: the phase finishes within 20 minutes`, false, "stopped by the time limit");
  process.exit(2);
}, 20 * 60 * 1000);
watchdog.unref();
try {
  await run();
  process.exitCode = failures === 0 ? 0 : 1;
} catch (error) {
  check(`${mode}: the phase runs to the end`, false, error instanceof Error ? (error.stack ?? error.message) : String(error));
  process.exitCode = 2;
}
