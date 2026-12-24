import { h } from "../dom";
import type { App, Route } from "../main";

export const ONBOARDING_KEY = "makingrest.onboarding";
let activeOverlay: HTMLElement | null = null;

/** First-run setup. Everything else is discoverable in the three main workspaces. */
export function openOnboarding(app: App) {
  if (activeOverlay) {
    activeOverlay.focus({ preventScroll: true });
    return;
  }
  const previous = document.activeElement as HTMLElement | null;
  let closed = false;
  const card = h("div.onboard-card", {
    role: "dialog",
    "aria-modal": "true",
    "aria-labelledby": "onboard-title",
    tabindex: "-1",
  });
  const overlay = h("div.onboard-overlay", card);
  activeOverlay = overlay;

  function close() {
    if (closed) return;
    closed = true;
    localStorage.setItem(ONBOARDING_KEY, "1");
    document.removeEventListener("keydown", onKey);
    overlay.remove();
    activeOverlay = null;
    previous?.focus({ preventScroll: true });
  }

  function go(route: Route, tab?: string) {
    close();
    if (tab) sessionStorage.setItem("settings-tab", tab);
    app.go(route);
  }

  function onKey(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      close();
      return;
    }
    if (event.key !== "Tab") return;
    const controls = [...card.querySelectorAll<HTMLElement>("button")];
    const first = controls[0];
    const last = controls[controls.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last?.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first?.focus();
    }
  }

  card.append(
    h("div.onboard-head",
      h("div", h("h2", { id: "onboard-title" }, "Welcome to ", h("em", "MakingRest"))),
      h("button.btn.btn-quiet.btn-small.onboard-skip", { type: "button", onclick: close }, "Close")),
    h("div.onboard-body",
      h("div.onboard-ready-grid",
        h("button.btn.btn-dark", { type: "button", onclick: () => go({ view: "settings" }, "keys") }, "Choose model"),
        h("button.btn.btn-line", { type: "button", onclick: () => go({ view: "new" }) }, "New run"))),
  );
  document.addEventListener("keydown", onKey);
  document.body.append(overlay);
  card.querySelector<HTMLElement>("button")?.focus();
}
