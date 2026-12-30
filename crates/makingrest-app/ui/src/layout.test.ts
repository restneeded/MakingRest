// Where the run options and the shared popup land on a real page: window sizes, scales, long
// labels and the keyboard.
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
      // The executor's list shows only with Multi-model on.
      if (view === "New run") click("label.switch", "Hand the work to a second model this time");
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
      left: Math.round(main.getBoundingClientRect().left), right: Math.round(main.getBoundingClientRect().left + main.clientWidth), height: innerHeight,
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
  test(`${view}: an open model list stays inside the window`, { skip }, () =>
    eachSize(view, async (at) => {
      const wrong: string[] = [];
      for (const index of [0, 1]) {
        const { button, pop, list, left, right, height } = await popup(index);
        if (pop.top < 0 || pop.bottom > height) wrong.push(`${at}, picker ${index + 1}: ${pop.top} to ${pop.bottom} of ${height}`);
        if (pop.left < left || pop.right > right) wrong.push(`${at}, picker ${index + 1}: ${pop.left} to ${pop.right}, page ${left} to ${right}`);
        if (pop.top < button.bottom && pop.bottom > button.top) wrong.push(`${at}, picker ${index + 1}: covers its button`);
        if (list.bottom - list.top < 60) wrong.push(`${at}, picker ${index + 1}: the list is ${list.bottom - list.top} tall`);
        await page.press("Escape");
      }
      return wrong;
    }));
}

test("an open model list still fits after the window shrinks", { skip }, async () => {
  await page.size(1920, 1080, 1);
  await open("New run");
  await popup(0);
  await page.size(980, 640, 1);
  const bottom = await page.run(() => document.querySelector(".picker-pop")!.getBoundingClientRect().bottom);
  assert.ok(bottom <= 640, `the list ends at ${Math.round(bottom)} of 640`);
});

test("a model list opens on the side with room and stays there as it is searched", { skip }, async () => {
  await page.size(1320, 860, 1);
  await open("Settings");
  const sides = await page.run(async () => {
    const picker = document.querySelector(".picker")!;
    const button = picker.querySelector<HTMLElement>(".picker-btn")!;
    const pop = picker.querySelector<HTMLElement>(".picker-pop")!;
    const search = pop.querySelector("input")!;
    const page = document.querySelector<HTMLElement>(".page")!;
    page.style.paddingTop = page.style.paddingBottom = "1000px";
    const side = () => pop.getBoundingClientRect().top > button.getBoundingClientRect().top ? "down" : "up";
    const seen: string[] = [];
    for (const block of ["start", "end"] as const) {
      button.scrollIntoView({ block });
      button.click();
      await new Promise((r) => setTimeout(r, 300));
      seen.push(side());
      search.value = "nothing has this name";
      search.dispatchEvent(new Event("input"));
      const gap = side() === "up" ? button.getBoundingClientRect().top - pop.getBoundingClientRect().bottom : pop.getBoundingClientRect().top - button.getBoundingClientRect().bottom;
      seen.push(`${side()} ${Math.round(gap)}`);
      button.click();
    }
    return seen;
  });
  assert.deepEqual(sides, ["down", "down 6", "up", "up 6"]);
});

test("the executor list of a run stays inside the page", { skip }, () =>
  eachSize("Runs", async (at) => {
    const { pop, right } = await popup(1);
    await page.press("Escape");
    return pop.right > right ? [`${at}: ends at ${pop.right} of ${right}`] : [];
  }, "openrouter:short"));

test("the model button of a run is cut to the page", { skip }, () =>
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

test("an open app offered in Settings shows its name", { skip }, async () => {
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

test("a row of choices has its border", { skip }, async () => {
  await page.size(1320, 860, 1);
  await open("New run");
  assert.equal(await page.run(() => getComputedStyle(document.querySelector("div.seg")!).borderTopStyle), "solid");
});

const outline = () => page.run(() => {
  const style = getComputedStyle(document.activeElement!);
  return [document.activeElement!.className.split(" ")[0], style.outlineStyle];
});

test("the keyboard shows where it is in the model picker", { skip }, async () => {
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

test("choosing a model goes back to its button", { skip }, async () => {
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

test("leaving the model list with Tab closes it", { skip }, async () => {
  await page.size(980, 640, 1);
  await open("New run");
  await popup(0);
  await page.run(() => [...document.querySelectorAll<HTMLElement>(".picker")[0].querySelectorAll<HTMLElement>("button")].at(-1)!.focus());
  await page.press("Tab");
  assert.equal((await state()).closed, true);
});

test("changing the model of a run leaves the focus on its button", { skip }, async () => {
  await page.size(980, 640, 1);
  await open("Runs");
  await popup(0);
  const focus = await page.run(async () => {
    const row = document.querySelector<HTMLElement>(".picker-row:not(.on)")!;
    row.focus();
    row.click();
    for (let i = 0; i < 200 && !document.querySelector(".toast"); i++) await new Promise((r) => setTimeout(r, 25));
    await new Promise((r) => setTimeout(r, 100));
    return document.activeElement === document.querySelector(".picker-btn");
  });
  assert.equal(focus, true);
});

test("the approved apps of a new run show their names beside long titles", { skip }, async () => {
  await page.size(980, 640, 1);
  await open("New run");
  const [shown, needed, inside] = await page.run(async () => {
    const button = (text: string) => [...document.querySelectorAll("button")].find((b) => b.textContent === text && b.getClientRects().length);
    button("Allow")!.click();
    button("Approve more apps for this run")!.click();
    for (let i = 0; i < 200 && !document.querySelector(".win .t"); i++) await new Promise((r) => setTimeout(r, 25));
    const name = document.querySelector(".win .t")!;
    const list = document.querySelector(".win-list")!;
    return [name.clientWidth, name.scrollWidth, list.scrollWidth <= list.clientWidth];
  });
  assert.ok(Number(shown) >= Number(needed), `${shown}px of ${needed}px`);
  assert.equal(inside, true);
});

// The screens around the run options, with long names and paths in every list.
type Step = [selector: string, text: string];
const SCREENS: Record<string, Step[]> = {
  "Runs": [[".nav button", "Runs"]],
  "Runs, renaming": [[".nav button", "Runs"], [".rename-btn", ""]],
  "Run screenshots": [[".nav button", "Runs"], ["tr.click", "Create a player cheat menu"], [".tabs button", "Shots"]],
  "Run, Options open": [[".nav button", "Runs"], ["tr.click", "Create a player cheat menu"], [".resume-options summary", "Options"]],
  "Memory games": [[".nav button", "Memory"]],
  "Memory game profile": [[".nav button", "Memory"], ["button", "Edit profile"], ["button", "Merge"]],
  "Memory preview": [[".nav button", "Memory"], ["button", "Preview"]],
  "Memory notes": [[".nav button", "Memory"], [".tabs button", "Notes"], [".mem-item", ""]],
  "Memory runs": [[".nav button", "Memory"], [".tabs button", "Runs"]],
  "Menus": [[".nav button", "Menus"]],
  "Settings, Model": [[".nav button", "Settings"]],
  "Settings, Behavior": [[".nav button", "Settings"], [".tabs button", "Behavior"], ["button", "Pick from open apps"]],
  "Settings, Keys": [[".nav button", "Settings"], [".tabs button", "Keys"]],
  "Settings, System": [[".nav button", "Settings"], [".tabs button", "System"]],
  "Settings, Advanced": [[".nav button", "Settings"], [".tabs button", "Advanced"]],
  "Welcome": [[".nav button", "Settings"], [".tabs button", "Advanced"], ["button", "Show welcome"]],
};

async function openScreen(name: string, storage: Record<string, string> = {}) {
  await page.open({ "makingrest.onboarding": "1", ...storage });
  await page.run(async (steps) => {
    const long = "A long name that goes on and on ".repeat(5).trim();
    const word = "averylongidentifierwithoutanybreaks_".repeat(4);
    const hash = "ab12".repeat(16);
    const memory = (id: number) => ({ id, kind: "preference", status: "active", scope: `workspace ${long}`, project_id: null, source: "model", note: `${long} ${word}`, context: word,
      error: word, attempted_fix: long, outcome: "", confidence: .8, confirmations: 3, contradictions: 0, shown: 3, helped: 2, misled: 1, linked: [], created_ms: 1, updated_ms: 1, pinned: true,
      distinct_runs: 2, last_used_ms: 1, origin: "self_admission", topic: "command", slot: "build", why: word, paths: [`C:\\${word}`], tokens: 55, game_id: "g1", target_hash: hash });
    const fact = { source: "db", id: 1, source_id: "1", game_id: "g1", target_hash: hash, kind: "offset", key: word, value: word, status: "verified", confidence: "high", evidence: word, run_id: word,
      tool: "re_find", updated_at: 1, stale: false, stale_reason: null, outranked: false, conflict: true, is_current: true };
    const crash = { id: 1, game_id: "g1", signature: word, target_hash: hash, exception_code: 5, exception_name: "ACCESS_VIOLATION", module: `${word}.dll`, rva: 4096, root_cause: long,
      fix_status: "diagnosed", dump_path: null, count: 3, run_id: word, first_seen: 1, last_seen: 1 };
    const brief = { game_id: "g1", game: long, target_hash: hash, text: `${long}\n${word}`, tokens: 300, limit: 500, facts_included: 5, facts_omitted: 5, crashes_included: 1, crashes_omitted: 0,
      records_included: 2, records_omitted: 0, stale_included: 1, record_ids: [] };
    const profile = { name: long, exe_name: `${word}.exe`, engine: "unity_il2cpp", anti_cheat: "dma_aware", preferred_mode: "external", notes: word };
    const game = (id: string) => ({ ...profile, id, current_hash: hash, current_version: "1", targets: 1, facts: 9, offsets: 1, signatures: 1, crashes: 1, open_crashes: 1, recipes: 1, stale_facts: 1,
      lessons: 1, stale: true, last_seen: 1, last_run_ms: 1 });
    const slot = { slot: "build", record_id: 1, action: word, context: "", confidence: .8, updated_at: 1 };
    const answers: Record<string, (value: any, args: any) => unknown> = {
      list_windows: () => ({ windows: [{ id: 1, title: long, process_name: "long-process-name.exe", minimized: false, foreground: false }] }),
      list_runs: (runs) => runs.map((r: any) => ({ ...r, goal: `${r.goal} ${long} ${word}`, project: word, detail: long, game: long })),
      active_runs: () => [],
      run_detail: (run) => ({ ...run, summary: { ...run.summary, workdir: `C:\\${word}`, game_dir: `D:\\${word}` }, screens: (window as any).testScreens ?? ["shot-1.png", "shot-2.png"] }),
      screenshot: () => {
        const canvas = Object.assign(document.createElement("canvas"), { width: 1600, height: 1000 });
        canvas.getContext("2d")!.fillRect(0, 0, 1600, 1000);
        return canvas.toDataURL();
      },
      memory_games: () => [game("g1"), game("g2")],
      memory_game: (_, args) => ({
        profile: { ...profile, id: args.id ?? args.gameId ?? "g1", created_at: 1, updated_at: 1 },
        targets: [{ game_id: "g1", target_hash: hash, exe_path: word, arch: "x64", size: 1, version_label: word, role: "main", module: `${word}.dll`, is_current: true, first_seen: 1, last_seen: 1 }],
        facts: [fact], crashes: [crash], recipe: { build: slot, launch: slot, verify: slot, menu: null, mode: null, target_hash: null }, records: [memory(1)], brief, stale_facts: 1, stale_targets: 1,
      }),
      memory_projects: () => [{ id: "p1", name: long, paths: [], scanned_ms: 1, records: 3 }],
      memory_playbook: () => [memory(1), memory(2)],
      memory_history: () => [{ at_ms: 1, change: "a_change", reason: word }],
      memory_game_brief: () => brief,
      memory_run: () => ({
        phases: [{ phase: "start", tokens: 1000, injections: 3 }], total_tokens: 100, shown: [{ id: 1, step: 1, phase: "start", tokens: 4, kind: "fact", note: word, outcome: "no outcome yet" }],
        candidates: [{ step: 1, signal: "self_admission", candidate: 1, fate: "merged into another record", record: 4, note: word }], game_id: "g1", game: long, target_hash: hash, mode: "external",
        game_brief: { game: long, game_id: "g1", target_hash: hash, tokens: 1, facts: 1, facts_omitted: 1, stale: 1, crashes: 1, notes: 1 }, brief_preview: brief, target_facts: [fact],
        target_crashes: [crash], written: [memory(3)],
      }),
      settings: (v) => ({ ...v, state_dir: `C:\\${word}`, config_path: `C:\\${word}\\config.toml`, memory_path: `C:\\${word}\\memory.db`,
        providers: [...v.providers, { ...v.providers[0], name: "a-provider-with-a-long-name", base_url: `https://${word}.example/api/v1`, api_key_env: "A_PROVIDER_WITH_A_LONG_NAME_API_KEY", about: long }] }),
      readiness: () => ({ ready: false, summary: long, checked_at_ms: Date.now(), items: ["ready", "missing", "stale", "unavailable"].map((state, i) =>
        ({ id: `i${i}`, title: long, state, version: word, detail: word, fix: `${word} ${long}`, action: i ? "Set this one up now" : null, required: !i })) }),
    };
    const inside = (window as any).__TAURI_INTERNALS__;
    const invoke = inside.invoke;
    inside.invoke = async (command: string, args: unknown) => {
      const value = await invoke(command, args);
      return answers[command] ? answers[command](structuredClone(value), args ?? {}) : value;
    };
    for (const [selector, text] of steps) {
      let found: HTMLElement | undefined;
      for (let i = 0; i < 200 && !found; i++) {
        found = [...document.querySelectorAll<HTMLElement>(selector)].find((e) => e.getClientRects().length && e.textContent!.startsWith(text));
        if (!found) await new Promise((r) => setTimeout(r, 25));
      }
      if (!found) throw new Error(`no ${selector} ${text}`);
      found.click();
      await new Promise((r) => setTimeout(r, 150));
    }
  }, SCREENS[name]);
}

for (const name of Object.keys(SCREENS)) {
  test(`${name}: long text and larger text stay inside the page`, { skip }, async () => {
    const wrong: string[] = [];
    for (const text of TEXT) {
      await page.size(1320, 860, 1);
      await openScreen(name, text);
      for (const [width, height, scale] of SIZES) {
        await page.size(width, height, scale);
        const at = `${width}x${height} at ${scale * 100}%${text.spacing ? ", larger text" : ""}`;
        wrong.push(...await page.run((at) => {
          for (const a of document.getAnimations()) { try { a.finish(); } catch { /* it never ends */ } }
          const root = document.querySelector<HTMLElement>(".onboard-card, .mem-modal-card") ?? document.querySelector<HTMLElement>(".main")!;
          const box = root.getBoundingClientRect();
          const right = box.left + root.clientWidth;
          const found: string[] = [];
          if (box.top < -1 || box.bottom > innerHeight + 1 || box.left < -1 || box.right > innerWidth + 1) found.push("the window cuts it off");
          // The menu canvas and a wide table scroll sideways on their own.
          const scrolls = (e: Element) => e.matches(".mb-viewport, .card:has(> table.list)") && getComputedStyle(e).overflowX === "auto";
          for (const e of [root, ...root.querySelectorAll<HTMLElement>("*")]) {
            // What a closed fold holds has a place on the page but is not shown.
            if (!e.getClientRects().length || !e.checkVisibility() || e.matches("option, svg, svg *")) continue;
            let inScroll = false;
            for (let p: Element | null = e; p && p !== root; p = p.parentElement) inScroll ||= scrolls(p);
            if (inScroll) continue;
            const style = getComputedStyle(e);
            const label = `${e.tagName.toLowerCase()}.${e.className}`;
            if (e !== root && e.getBoundingClientRect().right > right + 1) found.push(`${label} ends past the page`);
            else if (!e.matches("input, select, textarea") && style.overflowX !== "visible" && style.textOverflow !== "ellipsis" && e.scrollWidth > e.clientWidth + 1) found.push(`${label} hides ${e.scrollWidth - e.clientWidth}px`);
          }
          const rename = root.querySelector(".rename-box input");
          if (rename && rename.getBoundingClientRect().width < 100) found.push(`the new name has ${Math.round(rename.getBoundingClientRect().width)}px`);
          return [...new Set(found)].map((what) => `${at}: ${what}`);
        }, at));
      }
    }
    assert.deepEqual(wrong, []);
  });
}

/** Tabs until a control that matches has the focus. */
async function tabTo(selector: string) {
  for (let i = 0; i < 60; i++) {
    await page.press("Tab");
    if (await page.run((selector) => document.activeElement!.matches(selector), selector)) return;
  }
  assert.fail(`Tab never reaches ${selector}`);
}

for (const [name, row] of [["Memory games", ".game-row"], ["Memory notes", ".mem-item"], ["Memory runs", ".mem-item"]]) {
  test(`${name}: the keyboard chooses a row and stays on it`, { skip }, async () => {
    await page.size(980, 640, 1);
    await openScreen(name);
    await tabTo(`${row}:not(.on)`);
    assert.deepEqual(await outline(), [row.slice(1), "solid"]);
    await page.press("Enter");
    const now = await page.run(async (row) => {
      await new Promise((r) => setTimeout(r, 300));
      const rows = [...document.querySelectorAll(row)];
      return [rows.findIndex((r) => r.classList.contains("on")), rows.indexOf(document.activeElement!)];
    }, row);
    assert.deepEqual(now, [1, 1]);
  });
}

test("the keyboard opens a run, and a button in its row does only its own work", { skip }, async () => {
  await page.size(980, 640, 1);
  await openScreen("Runs");
  await tabTo("tr.click");
  assert.deepEqual(await outline(), ["click", "solid"]);
  await page.press("Tab");
  await page.press("Enter");
  assert.equal(await page.run(() => !!document.querySelector(".rename-box") && !!document.querySelector("tr.click")), true);
  await page.press("Escape");
  await openScreen("Runs");
  await tabTo("tr.click");
  await page.press("Enter");
  const opened = await page.run(async () => {
    for (let i = 0; i < 200 && !document.querySelector(".exec-model-pick"); i++) await new Promise((r) => setTimeout(r, 25));
    return !!document.querySelector(".exec-model-pick");
  });
  assert.equal(opened, true);
});

test("Tab stays in the welcome window and Escape goes back to its button", { skip }, async () => {
  await page.size(980, 640, 1);
  await openScreen("Welcome");
  // A click from a script does not give the button the focus.
  await page.run(() => {
    const show = [...document.querySelectorAll("button")].find((b) => b.textContent === "Show welcome")!;
    document.querySelector<HTMLElement>(".onboard-skip")!.click();
    show.focus();
    show.click();
  });
  const seen: unknown[] = [];
  for (let i = 0; i < 3; i++) {
    await page.press("Tab");
    seen.push(await page.run(() => [document.activeElement!.textContent, getComputedStyle(document.activeElement!).outlineStyle]));
  }
  await page.press("Escape");
  assert.deepEqual(seen, [["Choose model", "solid"], ["New run", "solid"], ["Close", "solid"]]);
  assert.equal(await page.run(() => document.activeElement!.textContent), "Show welcome");
});

test("the keyboard opens the Options of a run and reaches every control in them", { skip }, async () => {
  const wrong: string[] = [];
  for (const text of TEXT) {
    await openScreen("Run, Options open", text);
    await page.run(() => document.querySelector<HTMLElement>(".resume-options summary")!.click());
    for (const [width, height, scale] of SIZES) {
      await page.size(width, height, scale);
      const at = `${width}x${height} at ${scale * 100}%${text.spacing ? ", larger text" : ""}`;
      const bar = () => page.run(() => [...document.querySelectorAll(".stopbar, .stopbar > *, .stopbar > .head-actions > *")]
        .map((e) => { const { left, top, width, height } = e.getBoundingClientRect(); return [left, top, width, height].map(Math.round).join(" "); }));
      const closed = await bar();
      await page.run(() => document.querySelector<HTMLElement>(".resume-options summary")!.focus());
      await page.press("Enter");
      const seen: string[] = [];
      for (let i = 0; i < 9; i++) {
        await page.press("Tab");
        const [name, shown] = await page.run(() => {
          const e = document.activeElement!;
          const { left, top, right, bottom } = e.getBoundingClientRect();
          const main = document.querySelector(".main")!;
          const edge = main.getBoundingClientRect().left;
          const hit = document.elementFromPoint((left + right) / 2, (top + bottom) / 2);
          return [e.tagName === "INPUT" ? e.parentElement!.querySelector("span")!.textContent! : e.textContent!,
            left >= edge && right <= edge + main.clientWidth && top >= 0 && bottom <= innerHeight && !!hit && e.contains(hit)];
        }) as [string, boolean];
        seen.push(name);
        if (!shown) wrong.push(`${at}: ${name} is out of reach`);
      }
      assert.deepEqual(seen, ["Step limit", "Time limit", "Work folder", "Browse", "Game folder (read only)", "Browse", "With control", "Without control", "Compact"], at);
      await page.run(() => document.querySelector<HTMLElement>(".resume-options summary")!.focus());
      await page.press("Enter");
      assert.deepEqual(await bar(), closed, `${at}: closing Options puts the bar back`);
    }
  }
  assert.deepEqual(wrong, []);
});

/** Opens the shown screenshot of a run from the keyboard. */
async function openShot(key = "Enter") {
  await page.size(980, 640, 1);
  await openScreen("Run screenshots");
  await tabTo(".shot-open");
  assert.deepEqual(await outline(), ["shot-open", "solid"]);
  await page.press(key);
}

const shotState = () => page.run(() => ({
  open: document.querySelectorAll(".lightbox").length, inert: document.querySelector("#app")!.hasAttribute("inert"),
  focus: document.activeElement!.getAttribute("aria-label") ?? document.activeElement!.textContent,
}));
const SHOT_OPEN = { open: 1, inert: true, focus: "Close" };
const SHOT_CLOSED = { open: 0, inert: false, focus: "Enlarge shot-2.png" };

test("Enter and Space open a screenshot as a named modal dialog", { skip }, async () => {
  for (const key of ["Enter", " "]) {
    await openShot(key);
    assert.deepEqual(await shotState(), SHOT_OPEN, key);
    assert.deepEqual(await page.run(() => {
      const box = document.querySelector(".lightbox")!;
      return [box.getAttribute("role"), box.getAttribute("aria-modal"), box.getAttribute("aria-label"), box.querySelector("img")!.alt];
    }), ["dialog", "true", "Screenshot shot-2.png", "shot-2.png"]);
  }
});

test("Escape, Close and a click on a large screenshot go back to its button", { skip }, async () => {
  await openShot();
  for (const how of ["Escape", "Enter", " ", ".lightbox", ".lightbox img"]) {
    assert.deepEqual(await shotState(), SHOT_OPEN, how);
    if (how.startsWith(".")) await page.run((how) => document.querySelector<HTMLElement>(how)!.click(), how);
    else await page.press(how);
    assert.deepEqual(await shotState(), SHOT_CLOSED, how);
    await page.press("Enter");
  }
});

test("Tab stays on Close in a large screenshot and the page behind cannot be reached", { skip }, async () => {
  await openShot();
  for (const shift of [false, true]) {
    await page.press("Tab", shift);
    assert.deepEqual(await shotState(), SHOT_OPEN);
  }
  const reached = await page.run(() => [...document.querySelectorAll<HTMLElement>("#app button, #app textarea, #app [tabindex]")]
    .filter((e) => { e.focus(); return document.activeElement === e; }).length);
  assert.equal(reached, 0);
  // The focus comes back from a click on nothing too.
  await page.run(() => (document.activeElement as HTMLElement).blur());
  await page.press("Tab");
  assert.deepEqual(await shotState(), SHOT_OPEN);
});

test("a screenshot that arrives leaves the focus on the large view and on its button", { skip }, async () => {
  const arrive = (screens: string[]) => page.run(async (screens) => {
    (window as any).testScreens = screens;
    [...document.querySelectorAll<HTMLElement>(".tabs button")].find((b) => b.textContent === "Shots")!.click();
    const last = `Enlarge ${screens.at(-1)}`;
    for (let i = 0; i < 200 && document.querySelector(".shot-open")!.getAttribute("aria-label") !== last; i++) await new Promise((r) => setTimeout(r, 25));
  }, screens);
  await openShot();
  await arrive(["shot-1.png", "shot-2.png", "shot-3.png"]);
  assert.deepEqual(await shotState(), SHOT_OPEN);
  await page.press("Escape");
  assert.deepEqual(await shotState(), { ...SHOT_CLOSED, focus: "Enlarge shot-3.png" });
  await arrive(["shot-1.png", "shot-2.png", "shot-3.png", "shot-4.png"]);
  assert.deepEqual(await shotState(), { ...SHOT_CLOSED, focus: "Enlarge shot-4.png" });
});

test("leaving the run closes a large screenshot", { skip }, async () => {
  await openShot();
  await page.run(() => [...document.querySelectorAll<HTMLElement>(".nav button")].find((b) => b.textContent!.startsWith("Settings"))!.click());
  const { open, inert } = await shotState();
  assert.deepEqual([open, inert], [0, false]);
});

test("the screenshot fills its card, and Close stays beside the large one", { skip }, async () => {
  const wrong: string[] = [];
  for (const text of TEXT) {
    await openScreen("Run screenshots", text);
    for (const [width, height, scale] of SIZES) {
      await page.size(width, height, scale);
      const at = `${width}x${height} at ${scale * 100}%${text.spacing ? ", larger text" : ""}`;
      wrong.push(...await page.run((at) => {
        const found: string[] = [];
        const box = (selector: string) => document.querySelector(selector)!.getBoundingClientRect();
        const small = box(".shot-main");
        const card = document.querySelector(".shot-open")!.parentElement!;
        if (Math.abs(small.width - card.clientWidth) > 1 || Math.abs(small.width / small.height - 1.6) > .02) found.push(`the screenshot is ${small.width}x${small.height} in ${card.clientWidth}`);
        document.querySelector<HTMLElement>(".shot-open")!.click();
        for (const a of document.getAnimations()) { try { a.finish(); } catch { /* it never ends */ } }
        const large = box(".lightbox img");
        const close = box(".lightbox-close");
        if (large.width < 100 || large.left < 0 || large.top < 0 || large.right > innerWidth || large.bottom > innerHeight) found.push("the window cuts the large one off");
        if (close.left < 0 || close.top < 0 || close.right > innerWidth || (close.bottom > large.top && close.left < large.right)) found.push("Close is out of place");
        document.querySelector<HTMLElement>(".lightbox-close")!.click();
        return found.map((what) => `${at}: ${what}`);
      }, at));
    }
  }
  assert.deepEqual(wrong, []);
});

/** Opens the Memory preview from the keyboard, with a brief of this many lines. */
async function openMemoryPreview(lines = 1) {
  await page.size(980, 640, 1);
  await openScreen("Memory games");
  await page.run((lines) => {
    const inside = (window as any).__TAURI_INTERNALS__;
    const invoke = inside.invoke;
    inside.invoke = async (command: string, args: unknown) => {
      const value = await invoke(command, args);
      return command === "memory_game_brief" ? { ...value, text: "a line\n".repeat(lines) } : value;
    };
  }, lines);
  await tabTo("header.head .btn-line:first-child");
  await page.press("Enter");
  await page.run(async () => {
    for (let i = 0; i < 200 && !document.querySelector(".mem-modal-card pre"); i++) await new Promise((r) => setTimeout(r, 25));
  });
}

/** The control with the focus, by its place in the preview. */
const previewFocus = () => page.run(() => {
  const at = document.activeElement!;
  if (!at.closest(".mem-modal-card")) return `outside: ${at.tagName} ${at.textContent!.slice(0, 20)}`;
  return at.getAttribute("placeholder") ?? (at.tagName === "BUTTON" ? at.textContent! : at.tagName);
});

const previewClosed = () => page.run(() => ({
  open: !!document.querySelector(".mem-modal-overlay"), inert: document.querySelector("#app")!.hasAttribute("inert"), focus: document.activeElement!.textContent,
}));

test("the Memory preview is a named modal dialog that takes the focus", { skip }, async () => {
  await openMemoryPreview();
  assert.deepEqual(await page.run(() => {
    const card = document.querySelector(".mem-modal-card")!;
    return [card.getAttribute("role"), card.getAttribute("aria-modal"), document.getElementById(card.getAttribute("aria-labelledby")!)?.textContent];
  }), ["dialog", "true", "What a run sees"]);
  assert.equal(await previewFocus(), "Close");
});

for (const [name, lines, stops] of [
  ["Tab", 1, ["Close", "SELECT", "SELECT", "Goal of the run", "Try a memory search"]],
  ["Tab, with a brief that scrolls,", 80, ["Close", "SELECT", "SELECT", "Goal of the run", "PRE", "Try a memory search"]],
] as [string, number, string[]][]) {
  test(`${name} stays in the Memory preview both ways`, { skip }, async () => {
    await openMemoryPreview(lines);
    for (const shift of [false, true]) {
      const seen = [await previewFocus()];
      for (let i = 0; i < stops.length; i++) {
        await page.press("Tab", shift);
        seen.push(await previewFocus());
      }
      assert.deepEqual(seen, shift ? ["Close", ...stops.toReversed()] : [...stops, "Close"]);
    }
  });
}

test("Tab stays in the Memory preview when a found text that scrolls comes last", { skip }, async () => {
  await openMemoryPreview();
  await page.run(async () => {
    const inside = (window as any).__TAURI_INTERNALS__;
    const invoke = inside.invoke;
    inside.invoke = (command: string, args: unknown) => command === "memory_game_search" ? Promise.resolve(Array(80).fill("a line")) : invoke(command, args);
    const query = document.querySelector<HTMLInputElement>("[placeholder='Try a memory search']")!;
    query.value = "line";
    query.dispatchEvent(new Event("input"));
    for (let i = 0; i < 200 && document.querySelectorAll(".mem-modal-card pre").length < 2; i++) await new Promise((r) => setTimeout(r, 25));
  });
  await page.press("Tab", true);
  assert.equal(await previewFocus(), "PRE");
  await page.press("Tab");
  assert.equal(await previewFocus(), "Close");
});

test("Tab comes back into the Memory preview after a click on its text", { skip }, async () => {
  for (const [shift, stop] of [[false, "Close"], [true, "Try a memory search"]] as const) {
    await openMemoryPreview();
    await page.run(() => document.querySelector<HTMLElement>(".mem-modal-card")!.focus());
    await page.press("Tab", shift);
    assert.equal(await previewFocus(), stop);
  }
});

test("Escape, Close and a click beside the Memory preview go back to its button", { skip }, async () => {
  for (const how of ["Escape", "Enter", "beside"]) {
    await openMemoryPreview();
    if (how === "beside") await page.run(() => document.querySelector<HTMLElement>(".mem-modal-overlay")!.click());
    else await page.press(how);
    assert.deepEqual(await previewClosed(), { open: false, inert: false, focus: "Preview" }, how);
  }
});

test("the page behind the Memory preview cannot be reached", { skip }, async () => {
  await openMemoryPreview();
  const reached = await page.run(() => [...document.querySelectorAll<HTMLElement>("#app button, #app input, #app select, #app [tabindex]")]
    .filter((e) => { e.focus(); return document.activeElement === e; }).length);
  assert.equal(reached, 0);
  assert.equal(await previewFocus(), "Close");
  await page.press("Escape");
  await page.press("Enter");
  assert.equal(await previewFocus(), "Close", "it opens again");
  assert.equal(await page.run(() => document.querySelectorAll(".mem-modal-overlay").length), 1);
});
