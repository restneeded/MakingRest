import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { api, InterviewQuestion, StartRequest } from "../api";
import { h, clear, toast, errorText } from "../dom";
import { blankDraft, startRequest } from "../run-draft";
import type { App } from "../main";

// The New run screen: a goal, its images, and Start. The interview fills in the settings,
// and asks a few questions first when it needs to.

export function newRunView(app: App): HTMLElement {
  let goalImages: string[] = [];
  let busy = false;
  /** The request being asked about, or null while the goal is edited. */
  let asking: StartRequest | null = null;
  // Every answer so far, because each call applies them all to the same first request.
  const answers = new Map<string, string>();

  const page = h("div.page");
  const body = h("div.simple");
  const errorBox = h("div");

  // ----- start -----
  const goalInput = h("textarea.goal.goal-big", {
    placeholder: "What should MakingRest do?",
    onkeydown: (e: KeyboardEvent) => { if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) start(); },
  }) as HTMLTextAreaElement;
  const startBtn = h("button.btn.btn-dark.btn-big", { onclick: start }, "Start");
  const continueBtn = h("button.btn.btn-dark.btn-big", { onclick: proceed }, "Continue");
  const backBtn = h("button.btn.btn-line", { onclick: back }, "Back");

  function setBusy(on: boolean) {
    busy = on;
    for (const el of [goalInput, startBtn, continueBtn, backBtn]) el.toggleAttribute("disabled", on);
    startBtn.textContent = on ? "Starting\u2026" : "Start";
    continueBtn.textContent = on ? "Starting\u2026" : "Continue";
  }

  /** Runs one submission at a time and shows why it failed. */
  async function submit(work: () => Promise<void>) {
    if (busy) return;
    clear(errorBox);
    setBusy(true);
    try {
      await work();
    } catch (e) {
      clear(errorBox, h("div.notice.err", errorText(e)));
    } finally {
      setBusy(false);
    }
  }

  function start() {
    return submit(async () => {
      const draft = { ...blankDraft(), goal: goalInput.value, goalImages: [...goalImages], moreOpen: true };
      answers.clear();
      await interview(startRequest(draft, await api.defaults()), false);
    });
  }

  function proceed() {
    const request = asking;
    if (request) return submit(() => interview(request, true));
  }

  async function interview(request: StartRequest, asked: boolean) {
    const result = await api.runInterview({ request, answers: [...answers].map(([id, value]) => ({ id, value })), asked });
    if (result.action === "ask") {
      asking = request;
      showQuestions(result.questions);
      return;
    }
    const id = await api.start(result.request);
    toast(`Run ${id} started`);
    app.refreshSide();
    app.go({ view: "run", id });
  }

  // ----- questions -----
  function questionField(q: InterviewQuestion): HTMLElement {
    // A question asked again keeps the answer it had, to correct.
    answers.set(q.id, answers.get(q.id) ?? "");
    const input = h("input", {
      type: "text", value: answers.get(q.id), "aria-label": q.prompt,
      oninput: () => setAnswer(input.value),
      onkeydown: (e: KeyboardEvent) => { if (e.key === "Enter") proceed(); },
    }) as HTMLInputElement;
    const buttons = q.options.map((value) => ({ value, el: h("button", { type: "button", onclick: () => { input.value = value; setAnswer(value); } }, value) }));
    function setAnswer(value: string) {
      answers.set(q.id, value);
      markChosen();
    }
    function markChosen() {
      for (const { value, el } of buttons) {
        el.classList.toggle("on", value === input.value);
        el.setAttribute("aria-pressed", String(value === input.value));
      }
    }
    markChosen();
    return h("div.field", h("div", q.prompt),
      buttons.length ? h("div.seg.answers", buttons.map((b) => b.el)) : null,
      input);
  }

  function showQuestions(questions: InterviewQuestion[]) {
    clear(body, questions.map(questionField), h("div.start-row", continueBtn, backBtn), errorBox);
  }

  function showGoal() {
    clear(body, goalInput, goalDrop, h("div.start-row", startBtn), errorBox);
  }

  function back() {
    if (busy) return;
    asking = null;
    answers.clear();
    clear(errorBox);
    showGoal();
  }

  // ----- visual goal images -----
  const IMAGE_EXT = ["png", "jpg", "jpeg", "gif", "webp"];
  const isImage = (path: string) => IMAGE_EXT.includes((path.split(".").pop() || "").toLowerCase());
  const goalThumbs = h("div.goal-thumbs");
  const goalDrop = h("div.goal-drop");
  const previews = new Map<string, Promise<string>>();
  function addImages(paths: string[]) {
    // The request is already made, so an image added now would not be in it.
    if (busy || asking) return;
    const images = paths.filter(isImage);
    if (paths.length && !images.length) { toast("Visual goal images must be png, jpg, gif, or webp", true); return; }
    for (const path of images) if (!goalImages.includes(path)) goalImages.push(path);
    renderGoalImages();
  }
  function renderGoalImages() {
    clear(goalThumbs, goalImages.map((path) => {
      const img = h("img", { alt: "" }) as HTMLImageElement;
      if (!previews.has(path)) previews.set(path, api.imagePreview(path));
      previews.get(path)!.then((src) => img.setAttribute("src", src)).catch(() => {});
      const name = path.split(/[\\/]/).pop() || path;
      return h("div.goal-thumb", { title: path }, img,
        h("button.x", { type: "button", title: "Remove", onclick: () => {
          if (busy) return;
          goalImages = goalImages.filter((x) => x !== path);
          renderGoalImages();
        } }, "\u00d7"),
        h("span.n", name));
    }));
  }
  clear(goalDrop,
    h("div.goal-drop-row",
      h("button.btn.btn-quiet", { type: "button", onclick: async () => {
        const picked = await open({ multiple: true, filters: [{ name: "Images", extensions: IMAGE_EXT }] });
        if (Array.isArray(picked)) addImages(picked);
        else if (typeof picked === "string") addImages([picked]);
      } }, "+ Add images")),
    goalThumbs);
  getCurrentWebview().onDragDropEvent((event) => {
    const payload = event.payload;
    if (payload.type === "enter" || payload.type === "over") goalDrop.classList.add("over");
    else goalDrop.classList.remove("over");
    if (payload.type === "drop") addImages(payload.paths);
  }).then((unlisten) => app.onLeave(unlisten)).catch(() => {});

  showGoal();
  clear(page, h("header.head", h("div", h("h1", "New run"))), body);
  return page;
}
