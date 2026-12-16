// A minimal W3C WebDriver client for the end-to-end tests.
//
// It talks only to tauri-driver on this computer (127.0.0.1), with Node's
// built-in fetch: no npm package, so nothing is added to QFO's dependency
// tree and the privacy guard's npm rules stay as they are. This is test
// code; it is not part of the app.

import { pngFromBase64 } from "./files.mjs";

const ELEMENT = "element-6066-11e4-a52e-4f735466cecf";

export const KEY = {
  Tab: "",
  Enter: "",
  Shift: "",
  Control: "",
  Alt: "",
  Escape: "",
  Space: "",
  PageUp: "",
  PageDown: "",
  End: "",
  Home: "",
  ArrowLeft: "",
  ArrowUp: "",
  ArrowRight: "",
  ArrowDown: "",
  Delete: "",
  Backspace: "",
  Meta: "",
};

export class WebDriverError extends Error {
  constructor(method, path, status, value) {
    super(`${method} ${path}: ${status} ${value?.error ?? ""} ${value?.message ?? ""}`.trim());
    this.status = status;
    this.code = value?.error;
  }
}

export class Driver {
  constructor(port = 4444, { timeoutMs = 60_000 } = {}) {
    this.base = `http://127.0.0.1:${port}`;
    this.timeoutMs = timeoutMs;
    this.session = null;
  }

  async call(method, path, body, { timeoutMs = this.timeoutMs } = {}) {
    let res;
    try {
      res = await fetch(this.base + path, {
        method,
        headers: body === undefined ? {} : { "content-type": "application/json" },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: AbortSignal.timeout(timeoutMs),
      });
    } catch (e) {
      // Say which WebDriver call hung, not just "the operation was aborted".
      if (e?.name === "TimeoutError" || e?.name === "AbortError") {
        throw new Error(`WebDriver ${method} ${path.replace(/\/session\/[^/]+/, "/session/…")} got no answer in ${timeoutMs / 1000} s`);
      }
      throw e;
    }
    const text = await res.text();
    let json = {};
    try {
      json = text ? JSON.parse(text) : {};
    } catch {
      json = { value: { error: "bad json", message: text.slice(0, 200) } };
    }
    if (!res.ok) throw new WebDriverError(method, path, res.status, json.value);
    return json.value;
  }

  s(path) {
    if (!this.session) throw new Error("no WebDriver session");
    return `/session/${this.session}${path}`;
  }

  /** Waits until the driver answers /status. */
  async waitReady(ms = 30_000) {
    const end = Date.now() + ms;
    for (;;) {
      try {
        await this.call("GET", "/status");
        return;
      } catch (e) {
        if (Date.now() > end) throw e;
        await sleep(250);
      }
    }
  }

  async start(capabilities) {
    // Starting the app and attaching to its webview can be slow on a cold CI
    // runner (WebView2 especially), so a new session gets longer.
    const v = await this.call("POST", "/session", { capabilities: { alwaysMatch: capabilities } }, { timeoutMs: 150_000 });
    this.session = v.sessionId;
    return v;
  }

  async quit() {
    if (!this.session) return;
    try {
      await this.call("DELETE", this.s(""));
    } finally {
      this.session = null;
    }
  }

  title() {
    return this.call("GET", this.s("/title"));
  }

  /** The window as PNG bytes, checked (a real PNG of bounded size) before anyone writes it. */
  async screenshot() {
    return pngFromBase64(await this.call("GET", this.s("/screenshot")));
  }

  setRect(rect) {
    return this.call("POST", this.s("/window/rect"), rect);
  }

  /** Runs `body` (a function body) in the page with `args`. */
  exec(body, ...args) {
    return this.call("POST", this.s("/execute/sync"), { script: body, args });
  }

  /** Runs `body` in the page; it ends by calling `done(result)`, the last argument. */
  execAsync(body, ...args) {
    const script = `const done = arguments[arguments.length - 1]; ${body}`;
    return this.call("POST", this.s("/execute/async"), { script, args });
  }

  /** Calls a QFO command through the app's own IPC, as the interface does. */
  async invoke(cmd, args = {}) {
    const r = await this.execAsync(
      `window.__TAURI_INTERNALS__.invoke(arguments[0], arguments[1])
         .then((v) => done({ ok: v }), (e) => done({ err: e }));`,
      cmd,
      args,
    );
    if (r && "err" in r) throw new Error(`${cmd}: ${JSON.stringify(r.err)}`);
    return r?.ok;
  }

  async find(using, value) {
    const v = await this.call("POST", this.s("/element"), { using, value });
    return v[ELEMENT];
  }

  async findAll(using, value) {
    const v = await this.call("POST", this.s("/elements"), { using, value });
    return v.map((e) => e[ELEMENT]);
  }

  css(selector) {
    return this.find("css selector", selector);
  }

  xpath(x) {
    return this.find("xpath", x);
  }

  /** Waits for an element (css or xpath) and returns it. */
  async waitFor(selector, { ms = 15_000, xpath = false } = {}) {
    const end = Date.now() + ms;
    for (;;) {
      try {
        return await (xpath ? this.xpath(selector) : this.css(selector));
      } catch (e) {
        if (Date.now() > end) throw new Error(`not found after ${ms} ms: ${selector}`);
        await sleep(150);
      }
    }
  }

  /** Waits until `body` (run in the page) returns something truthy. */
  async waitUntil(body, { ms = 15_000, what = body, args = [] } = {}) {
    const end = Date.now() + ms;
    let last;
    for (;;) {
      try {
        last = await this.exec(body, ...args);
        if (last) return last;
      } catch (e) {
        last = e;
      }
      if (Date.now() > end) throw new Error(`timed out after ${ms} ms waiting for: ${what} (last: ${last})`);
      await sleep(200);
    }
  }

  click(el) {
    return this.call("POST", this.s(`/element/${el}/click`), {});
  }

  type(el, text) {
    return this.call("POST", this.s(`/element/${el}/value`), { text });
  }

  clear(el) {
    return this.call("POST", this.s(`/element/${el}/clear`), {});
  }

  text(el) {
    return this.call("GET", this.s(`/element/${el}/text`));
  }

  attr(el, name) {
    return this.call("GET", this.s(`/element/${el}/attribute/${encodeURIComponent(name)}`));
  }

  enabled(el) {
    return this.call("GET", this.s(`/element/${el}/enabled`));
  }

  /** Presses keys together, e.g. keys(KEY.Alt, KEY.ArrowDown). Modifiers first. */
  async keys(...combo) {
    const down = combo.map((value) => ({ type: "keyDown", value }));
    const up = [...combo].reverse().map((value) => ({ type: "keyUp", value }));
    await this.call("POST", this.s("/actions"), {
      actions: [{ type: "key", id: "keyboard", actions: [...down, ...up] }],
    });
    await this.call("DELETE", this.s("/actions"));
  }

  closeWindow() {
    return this.call("DELETE", this.s("/window"));
  }
}

export function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

/** An XPath string literal for any text (quotes included). */
export function xq(s) {
  if (!s.includes("'")) return `'${s}'`;
  if (!s.includes('"')) return `"${s}"`;
  return `concat('${s.split("'").join(`', "'", '`)}')`;
}

/** XPath for a button whose visible text or aria-label contains `text`. */
export function button(text) {
  const t = xq(text);
  return `//button[contains(normalize-space(.), ${t}) or contains(@aria-label, ${t})]`;
}
