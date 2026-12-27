import { api, UpdatePhase, UpdateStatus } from "../api";
import { clear, errorText, h, toast } from "../dom";

// The "App update" card of Settings, System. The app does the work and knows how far it is,
// so a download goes on when this page is left and is shown again when it is opened.

const BUSY: UpdatePhase[] = ["checking", "downloading", "cancelling", "verifying", "installing"];

const PILL: Record<UpdatePhase, [cls: string, text: string]> = {
  idle: ["plain", "Not checked"],
  checking: ["plain", "Checking"],
  current: ["ok", "Up to date"],
  available: ["missing", "Update available"],
  downloading: ["plain", "Downloading"],
  cancelling: ["plain", "Cancelling"],
  verifying: ["plain", "Verifying"],
  ready: ["ok", "Ready to install"],
  installing: ["plain", "Installing"],
};

const mb = (bytes: number) => `${Math.round(bytes / 1e6)} MB`;

/**
 * Tells how the update that closed the app went, when the app opens again. True when the card
 * has more to say than fits in a passing message.
 */
export function announceUpdate(s: UpdateStatus): boolean {
  if (s.phase === "installing") return true;
  if (!s.last) return false;
  if (s.last.ok) toast(`MakingRest was updated to ${s.last.version}`);
  else toast(`The update to MakingRest ${s.last.version} did not finish`, true);
  return !s.last.ok || !!s.last.message;
}

function message(s: UpdateStatus): string {
  const next = `MakingRest ${s.latest}`;
  // Offered only when its last install left files out.
  const again = s.latest === s.current;
  switch (s.phase) {
    case "idle": return "Checks the latest release on GitHub. Nothing is downloaded or installed until you ask.";
    case "checking": return "Checking the latest release on GitHub\u2026";
    case "current": return s.latest === s.current ? "This is the latest release." : `This is newer than the latest release, ${s.latest}.`;
    case "available": return `${again ? `${next} has to be installed again` : `${next} is out`}. The download is ${mb(s.size)}.`;
    case "downloading": return `Downloading ${next}: ${mb(s.received)} of ${mb(s.size)}`;
    case "cancelling": return "Cancelling the download\u2026";
    case "verifying": return "Comparing the download with its published checksum\u2026";
    case "ready": return `${next} is downloaded and matches its published checksum. Installing closes MakingRest and opens it again when it is done. No other window is shown.`;
    case "installing": return `Installing ${next}. This window closes when the installer is ready, and MakingRest opens again by itself. That can take a few minutes, so do not open it yourself.`;
  }
}

/** `version` is what the app runs as, shown before the first answer. */
export function updateCard(version: string): HTMLElement {
  const pill = h("span.pill.plain", "");
  const text = h("div.hint", "");
  const bar = h("div");
  const track = h("div.update-bar", { hidden: true }, bar);
  const actions = h("div.ready-actions");
  const error = h("div.err");
  const last = h("div");
  const card = h("div.ready-card.update-card",
    h("div.ready-head",
      h("div.ready-title", h("div.label", "App update"), h("h3", `MakingRest ${version}`), text),
      pill),
    track, actions, error, last,
    h("div.hint", "The DMA helper on the game PC is not updated here. Get its installer from the same release."));
  let shown: UpdatePhase | null = null;
  let status: UpdateStatus | null = null;
  /** Counts what was asked for, so a late answer does not replace a newer one. */
  let sequence = 0;

  function render(s: UpdateStatus) {
    if (!s.supported) {
      clear(text, "Only the Windows app can update itself. Build the new version from source.");
      pill.hidden = true;
      return;
    }
    status = s;
    clear(text, message(s));
    clear(error, s.error);
    clear(last, s.phase === "installing" ? null : lastInstall(s));
    bar.style.width = `${s.size ? Math.min(100, (s.received / s.size) * 100) : 0}%`;
    // The buttons stay as they are while only the progress changes, so they can be pressed.
    if (s.phase !== shown) {
      shown = s.phase;
      pill.className = `pill ${PILL[s.phase][0]}`;
      clear(pill, PILL[s.phase][1]);
      track.hidden = s.phase !== "downloading" && s.phase !== "verifying" && s.phase !== "installing";
      track.classList.toggle("busy", s.phase === "installing");
      clear(actions, buttons(s.phase));
    }
    if (BUSY.includes(s.phase)) later();
  }

  function lastInstall({ last }: UpdateStatus): HTMLElement | null {
    if (!last) return null;
    if (last.ok && !last.message) return h("div.hint", `Updated to ${last.version}.`);
    return h("div",
      h(last.ok ? "div.hint" : "div.err", last.ok
        ? `Updated to ${last.version}, but: ${last.message}`
        : `The update to ${last.version} did not finish. ${last.message}`),
      h("div.hint", `What the installer did: ${last.log}`));
  }

  function later() {
    const mine = sequence;
    window.setTimeout(() => {
      if (mine === sequence && card.isConnected) void ask(api.updateStatus);
    }, 500);
  }

  /** Does one step and shows where that left the update. */
  async function ask(step: () => Promise<UpdateStatus>) {
    const mine = ++sequence;
    try {
      const status = await step();
      if (mine === sequence) render(status);
    } catch (e) {
      if (mine !== sequence) return;
      const status = await api.updateStatus().catch(() => null);
      if (mine !== sequence) return;
      shown = null; // buttons that were turned off come back
      if (status) render(status);
      clear(error, errorText(e));
    }
  }

  function buttons(phase: UpdatePhase): HTMLElement[] {
    const button = (cls: string, label: string, run: () => void) =>
      h(`button.btn.${cls}`, { type: "button", onclick: run }, label);
    const check = (label: string) => button("btn-line", label, () => {
      shown = null;
      clear(error);
      clear(actions);
      pill.className = "pill plain";
      clear(pill, PILL.checking[1]);
      clear(text, "Checking the latest release on GitHub\u2026");
      void ask(api.updateCheck);
    });
    switch (phase) {
      case "idle": return [check("Check for updates")];
      case "current": return [check("Check again")];
      case "available": return [button("btn-dark", "Download update", () => void ask(api.updateDownload)), check("Check again")];
      case "downloading": case "verifying": return [button("btn-line", "Cancel", () => void ask(api.updateCancel))];
      case "ready": return [button("btn-dark", "Install and restart", () => void install()), check("Check again")];
      default: return [];
    }
  }

  async function install() {
    let working: number;
    try {
      working = (await api.activeRuns()).length;
    } catch (e) {
      clear(error, errorText(e));
      return;
    }
    if (working && !window.confirm(`${working === 1 ? "A run is" : `${working} runs are`} still working. A run goes on during the update, but its tools are replaced under it and may fail. Install anyway?`)) return;
    // The installer checks itself for some seconds before it runs and this window closes.
    if (status) render({ ...status, phase: "installing", error: null });
    await ask(async () => {
      await api.updateInstall();
      return api.updateStatus();
    });
  }

  void ask(api.updateStatus);
  return card;
}
