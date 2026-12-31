// The ?mock=1 preview in a real browser with no window, for tests of where things land on
// the page. It speaks to an installed Chromium itself, so the tests need no other package.
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

/** An installed Chromium, or null. MAKINGREST_TEST_BROWSER names another one. */
export function findBrowser(): string | null {
  const env = process.env;
  const cache = env.LOCALAPPDATA ? join(env.LOCALAPPDATA, "ms-playwright") : join(homedir(), ".cache/ms-playwright");
  const cached = existsSync(cache) ? readdirSync(cache).filter((d) => /^chromium-\d+$/.test(d)).sort().reverse() : [];
  const programs = [env.ProgramFiles, env["ProgramFiles(x86)"], env.LOCALAPPDATA].filter((p): p is string => !!p);
  return [
    env.MAKINGREST_TEST_BROWSER,
    ...programs.flatMap((p) => [join(p, "Microsoft/Edge/Application/msedge.exe"), join(p, "Google/Chrome/Application/chrome.exe")]),
    "/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/microsoft-edge",
    ...cached.flatMap((d) => ["chrome-win64/chrome.exe", "chrome-win/chrome.exe", "chrome-linux64/chrome", "chrome-linux/chrome"].map((f) => join(cache, d, f))),
  ].find((path) => !!path && existsSync(path)) ?? null;
}

export interface Page {
  /** Runs the function in the page. It sees only its arguments and the page. */
  run<A extends unknown[], T>(fn: (...args: A) => T | Promise<T>, ...args: A): Promise<T>;
  /** The size of the window in CSS pixels, and how many screen pixels each one takes. */
  size(width: number, height: number, scale: number): Promise<void>;
  press(key: string, shift?: boolean): Promise<void>;
  /** Loads the app again with these saved settings. */
  open(storage: Record<string, string>): Promise<void>;
  screenshot(): Promise<Buffer>;
  close(): Promise<void>;
}

const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));

export async function openPage(browser: string): Promise<Page> {
  const server = await createServer({
    root: fileURLToPath(new URL("..", import.meta.url)), configFile: false, logLevel: "error",
    server: { host: "127.0.0.1", port: 0, hmr: false, watch: null },
    // Found while the page loads, a package would load the page again.
    optimizeDeps: { noDiscovery: true, include: [] },
  });
  await server.listen();
  const address = server.httpServer!.address() as { port: number };
  const url = `http://127.0.0.1:${address.port}/?mock=1`;

  const profile = mkdtempSync(join(tmpdir(), "makingrest-ui-"));
  const child = spawn(browser, [
    "--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "--no-first-run",
    "--no-default-browser-check", "--disable-gpu", "--disable-extensions", "--disable-background-networking",
    "--no-sandbox", "about:blank",
  ], { stdio: "ignore" });
  const gone = new Promise<void>((done) => { child.once("exit", () => done()); child.once("error", () => done()); });

  let socket: WebSocket | null = null;
  async function close() {
    socket?.close();
    child.kill();
    await Promise.race([gone, wait(5000)]);
    await server.close();
    try { rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* the system clears it */ }
  }

  try {
    const portFile = join(profile, "DevToolsActivePort");
    let port = "";
    for (let i = 0; i < 300 && !port; i++) {
      if (existsSync(portFile)) port = readFileSync(portFile, "utf8").split("\n")[0].trim();
      if (!port) await wait(100);
    }
    if (!port) throw new Error(`${browser} did not start`);
    const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json() as { type: string; webSocketDebuggerUrl: string }[];
    const ws = new WebSocket(targets.find((t) => t.type === "page")!.webSocketDebuggerUrl);
    socket = ws;
    await new Promise((done, fail) => { ws.onopen = done; ws.onerror = fail; });

    let last = 0;
    const waiting = new Map<number, { done: (value: any) => void; fail: (error: Error) => void }>();
    ws.onmessage = (event) => {
      const reply = JSON.parse(String(event.data));
      const asked = waiting.get(reply.id);
      waiting.delete(reply.id);
      if (reply.error) asked?.fail(new Error(reply.error.message));
      else asked?.done(reply.result);
    };
    ws.onclose = () => { for (const { fail } of waiting.values()) fail(new Error("the browser closed")); };
    const send = (method: string, params: object = {}) => new Promise<any>((done, fail) => {
      waiting.set(++last, { done, fail });
      ws.send(JSON.stringify({ id: last, method, params }));
    });

    const page: Page = {
      async run(fn, ...args) {
        const reply = await send("Runtime.evaluate", {
          expression: `(${fn})(...${JSON.stringify(args)})`, awaitPromise: true, returnByValue: true,
        });
        if (reply.exceptionDetails) throw new Error(reply.exceptionDetails.exception?.description ?? reply.exceptionDetails.text);
        return reply.result.value;
      },
      async size(width, height, scale) {
        await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: scale, mobile: false });
        await page.run(() => new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
      },
      async press(key, shift = false) {
        const code = { Tab: 9, Escape: 27, Enter: 13, " ": 32, ArrowDown: 40, ArrowUp: 38 }[key] ?? 0;
        const event = { key, code: key === " " ? "Space" : key, windowsVirtualKeyCode: code, modifiers: shift ? 8 : 0 };
        // Enter and Space press a button only when they come with their character.
        const text = { Enter: "\r", " ": " " }[key];
        await send("Input.dispatchKeyEvent", text ? { ...event, type: "keyDown", text } : { ...event, type: "rawKeyDown" });
        await send("Input.dispatchKeyEvent", { ...event, type: "keyUp" });
      },
      async open(storage) {
        if (await page.run(() => location.protocol) !== "http:") await load();
        await page.run((saved) => { localStorage.clear(); sessionStorage.clear(); for (const [k, v] of Object.entries(saved)) localStorage.setItem(k, v); }, storage);
        await load();
      },
      async screenshot() {
        return Buffer.from((await send("Page.captureScreenshot", { format: "png" })).data, "base64");
      },
      close,
    };
    async function load() {
      await send("Page.navigate", { url });
      for (let i = 0; i < 300; i++) {
        // The page under it changes while it loads.
        if (await page.run(() => !!document.querySelector(".page h1")).catch(() => false)) {
          await page.run(async () => { await document.fonts.ready; });
          return;
        }
        await wait(50);
      }
      throw new Error("the app did not open");
    }
    return page;
  } catch (e) {
    await close();
    throw e;
  }
}
