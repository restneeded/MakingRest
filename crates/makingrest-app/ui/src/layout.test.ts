// Where the run options and the shared popup land on a real page: window sizes, scales, long
// labels and the keyboard. A test marked `todo` shows a known defect. It fails until the
// layout is fixed, without failing the suite; the fix takes the mark away.
import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { findBrowser, openPage, type Page } from "./test-browser.ts";

const browser = findBrowser();
const skip = browser ? false : "no Chromium, Chrome or Edge is installed";

// CSS pixels, then screen pixels for each. 980x640 is the smallest window and 1320x860 the
// first one; the others are a full 1920x1080 screen at that scale.
const SIZES = [[980, 640, 1], [1320, 860, 1], [1920, 1080, 1], [1536, 864, 1.25], [1280, 720, 1.5], [960, 540, 2]];
const TEXT: Record<string, string>[] = [{}, { "text-size": "1.25", spacing: "1.2" }];

type View = "New run" | "Settings" | "Runs";
let page: Page;
before(async () => { if (browser) page = await openPage(browser); });
after(async () => { await page?.close(); });

/** Opens a view with long names in every list. Runs opens the first run. */
async function open(view: View, storage: Record<string, string> = {}, executor = "openrouter:vendor/a-long-executor-model-identifier-with-qualifiers-2026-12-28-preview") {
  await page.open({ "makingrest.onboarding": "1", ...storage });
  await page.run(async (view, executor) => {
    const until = async (find: () => unknown) => {
      for (let i = 0; i < 200; i++) { if (find()) return; await new Promise((r) => setTimeout(r, 25)); }
      throw new Error(`${view} did not open`);
    };
    const inside = (window as any).__TAURI_INTERNALS__;
    const invoke = inside.invoke;
    inside.invoke = async (command: string, args: unknown) => {
      if (command === "list_windows") return { windows: [
        { id: 1, title: "A long window title that goes on ".repeat(6), process_name: "long-process-name.exe", minimized: false, foreground: false },
      ] };
      const value = await invoke(command, args);
      if (command === "list_monitors") return [...value, { ...value[0], index: 1, id: "1", primary: false, friendly_name: "A display with a long name ".repeat(6) }];
      if (command !== "run_detail") return value;
      const detail = structuredClone(value);
      Object.assign(detail.summary, { resumable: true, executor });
      return detail;
    };
    const click = (selector: string, text: string) =>
      [...document.querySelectorAll<HTMLElement>(selector)].filter((e) => e.textContent === text).at(-1)!.click();
    click(".nav button", view);
    if (view === "Runs") {
      await until(() => [...document.querySelectorAll(".main *")].some((e) => e.textContent === "Create a player cheat menu"));
      click(".main *", "Create a player cheat menu");
      await until(() => document.querySelectorAll(".exec-model-pick").length === 2);
    } else {
      await until(() => document.querySelectorAll(".picker").length === 2);
      for (const more of document.querySelectorAll("details")) more.open = true;
    }
  }, view, executor);
}

/** Opens a popup with its button in the middle of the window, and says where both are. */
function popup(index: number) {
  return page.run(async (index) => {
    const picker = document.querySelectorAll(".picker")[index];
    const button = picker.querySelector<HTMLElement>(".picker-btn")!;
    const pop = picker.querySelector<HTMLElement>(".picker-pop")!;
    button.scrollIntoView({ block: "center" });
    if (pop.hidden) button.click();
    await new Promise((r) => setTimeout(r, 50));
    for (const a of document.getAnimations()) { try { a.finish(); } catch { /* it never ends */ } }
    const box = (e: Element) => {
      const { left, top, right, bottom } = e.getBoundingClientRect();
      return { left: Math.round(left), top: Math.round(top), right: Math.round(right), bottom: Math.round(bottom) };
    };
    const main = document.querySelector(".main")!;
    return {
      button: box(button), pop: box(pop), list: box(pop.querySelector(".picker-list")!), foot: box(pop.querySelector(".picker-foot")!),
      right: Math.round(main.getBoundingClientRect().left + main.clientWidth), height: innerHeight,
    };
  }, index);
}

async function eachSize(view: View, check: (at: string) => Promise<string[]>, executor?: string) {
  const wrong: string[] = [];
  for (const text of TEXT) {
    await open(view, text, executor);
    for (const [width, height, scale] of SIZES) {
      await page.size(width, height, scale);
      wrong.push(...await check(`${width}x${height} at ${scale * 100}%${text.spacing ? ", larger text" : ""}`));
    }
  }
  assert.deepEqual(wrong, []);
}

for (const view of ["New run", "Settings", "Runs"] as View[]) {
  test(`${view}: an open model list stays inside the window`, { skip, todo: "C02: .picker-pop only opens down, at a fixed height" }, () =>
    eachSize(view, async (at) => {
      const wrong: string[] = [];
      for (const index of [0, 1]) {
        const { pop, height } = await popup(index);
        if (pop.top < 0 || pop.bottom > height) wrong.push(`${at}, picker ${index + 1}: ${pop.top} to ${pop.bottom} of ${height}`);
        await page.press("Escape");
      }
      return wrong;
    }));
}

test("an open model list still fits after the window shrinks", { skip, todo: "C02: .picker-pop is not placed again on resize" }, async () => {
  await page.size(1920, 1080, 1);
  await open("New run");
  await popup(0);
  await page.size(980, 640, 1);
  const bottom = await page.run(() => document.querySelector(".picker-pop")!.getBoundingClientRect().bottom);
  assert.ok(bottom <= 640, `the list ends at ${Math.round(bottom)} of 640`);
});

test("the executor list of a run stays inside the page", { skip, todo: "C02: .exec-model-pick .picker-pop is 440px from the left of its button" }, () =>
  eachSize("Runs", async (at) => {
    const { pop, right } = await popup(1);
    await page.press("Escape");
    return pop.right > right ? [`${at}: ends at ${pop.right} of ${right}`] : [];
  }, "openrouter:short"));

test("the model button of a run is cut to the page", { skip, todo: "C02: .exec-model and its button do not shrink" }, () =>
  eachSize("Runs", async (at) => {
    const { button, right } = await popup(1);
    await page.press("Escape");
    return button.right > right ? [`${at}: ends at ${button.right} of ${right}`] : [];
  }, `openrouter:vendor/${"long-model-identifier-".repeat(6)}`));

test("the list and the hint stay inside the popup", { skip }, async () => {
  for (const view of ["New run", "Runs"] as View[]) {
    await eachSize(view, async (at) => {
      const { pop, list, foot } = await popup(0);
      await page.press("Escape");
      return list.bottom > foot.top || foot.bottom > pop.bottom ? [`${view}, ${at}`] : [];
    });
  }
});

test("long names do not push the run options off the page", { skip }, () =>
  eachSize("New run", (at) => page.run((at) => {
    const main = document.querySelector(".main")!;
    const right = main.getBoundingClientRect().left + main.clientWidth;
    return [...main.querySelectorAll(".picker-btn, .inline > *, input, select")]
      .filter((e) => e.getClientRects().length && e.getBoundingClientRect().right > right + 1)
      .map((e) => `${at}: ${e.tagName} ${e.className}`);
  }, at)));

test("an open app offered in Settings shows its name", { skip, todo: "C02: the name lands in the 22px checkbox column of .win" }, async () => {
  await page.size(1320, 860, 1);
  await open("Settings");
  const [shown, needed] = await page.run(async () => {
    const button = (text: string) => [...document.querySelectorAll("button")].find((b) => b.textContent === text && b.getClientRects().length)!;
    button("Behavior").click();
    for (let i = 0; i < 200 && !button("Pick from open apps"); i++) await new Promise((r) => setTimeout(r, 25));
    button("Pick from open apps").click();
    for (let i = 0; i < 200 && !document.querySelector(".win .t"); i++) await new Promise((r) => setTimeout(r, 25));
    const name = document.querySelector(".win .t")!;
    return [name.clientWidth, name.scrollWidth];
  });
  assert.ok(shown >= needed, `${shown}px of ${needed}px`);
});

test("a row of choices has its border", { skip, todo: "C02: the later .seg rule for step filters takes it away" }, async () => {
  await page.size(1320, 860, 1);
  await open("New run");
  assert.equal(await page.run(() => getComputedStyle(document.querySelector("div.seg")!).borderTopStyle), "solid");
});

const outline = () => page.run(() => {
  const style = getComputedStyle(document.activeElement!);
  return [document.activeElement!.className.split(" ")[0], style.outlineStyle];
});

test("the keyboard shows where it is in the model picker", { skip, todo: "C02: .picker-btn and .picker-row drop the outline and look hovered" }, async () => {
  await page.size(980, 640, 1);
  await open("New run");
  await popup(0);
  await page.press("Tab");
  await page.press("Tab");
  const row = await outline();
  await page.press("Escape");
  assert.deepEqual([row, await outline()], [["picker-row", "solid"], ["picker-btn", "solid"]]);
});

const state = () => page.run(async () => {
  // A hidden element loses the focus only when the page is drawn.
  await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  return { focus: document.activeElement!.className, closed: document.querySelector<HTMLElement>(".picker-pop")!.hidden };
});

test("Escape closes the model list and goes back to its button", { skip }, async () => {
  await page.size(980, 640, 1);
  await open("New run");
  await popup(0);
  await page.press("Escape");
  assert.deepEqual(await state(), { focus: "picker-btn", closed: true });
});

test("choosing a model goes back to its button", { skip, todo: "C02: pick() closes the list with the focus still in it" }, async () => {
  await page.size(980, 640, 1);
  await open("New run");
  await popup(0);
  await page.run(() => {
    const row = document.querySelector<HTMLElement>(".picker-row")!;
    row.focus();
    row.click();
  });
  assert.deepEqual(await state(), { focus: "picker-btn", closed: true });
});

test("leaving the model list with Tab closes it", { skip, todo: "C02: only the mouse and Escape close the list" }, async () => {
  await page.size(980, 640, 1);
  await open("New run");
  await popup(0);
  await page.run(() => [...document.querySelectorAll<HTMLElement>(".picker")[0].querySelectorAll<HTMLElement>("button")].at(-1)!.focus());
  await page.press("Tab");
  assert.equal((await state()).closed, true);
});
