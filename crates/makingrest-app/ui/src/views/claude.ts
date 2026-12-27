import { api, ClaudeAccount, ClaudeSetup, ClaudeState, ClaudeStep } from "../api";
import { clear, errorText, h, toast } from "../dom";

// The "Claude Code (local)" card of Settings, Keys. Installing and signing in happen in a terminal
// that the app opens, so this card only says where that stands and asks again meanwhile.

const PILL: Record<ClaudeState, [cls: string, text: string]> = {
  not_installed: ["missing", "Not installed"],
  not_signed_in: ["missing", "Not signed in"],
  ready: ["ok", "Ready"],
  unknown: ["missing", "Not known"],
};

/** How a card that is ready says which account Claude Code uses. */
const ACCOUNT: Record<ClaudeAccount, string> = {
  plan: "Signed in with a Claude plan",
  api_key: "Using an API key, which is billed by use",
  bedrock: "Using Amazon Bedrock",
  vertex: "Using Google Vertex AI",
  foundry: "Using Microsoft Foundry",
  other: "Signed in",
};

const POLL_MS = 3000;
/** How long to look for a change after a terminal was opened that cannot be followed. */
const LOOK_FOR_MS = 10 * 60 * 1000;

function message(s: ClaudeSetup): string {
  if (s.working && s.state !== "ready") return "Go on in the terminal that opened. This card changes by itself when you are signed in.";
  switch (s.state) {
    case "not_installed": return "Claude Code is not installed. Installing opens a terminal that runs Anthropic's installer and then its sign in.";
    case "not_signed_in": return "Claude Code is installed, but not signed in. Signing in opens a terminal and Claude's page in your browser. An API key or cloud account set up in Claude Code works too.";
    case "unknown": return "Claude Code did not say whether you are signed in. An old version cannot, so update it.";
    case "ready": {
      const named = s.account === "plan" && s.plan;
      const account = named ? `Signed in with a ${named[0].toUpperCase()}${named.slice(1)} plan` : ACCOUNT[s.account ?? "other"];
      return `${account}. Pick Claude Opus or Claude Sonnet under Model.`;
    }
  }
}

export function claudeCard(): HTMLElement {
  const pill = h("span.pill.plain", "Checking");
  const text = h("div.hint", "Looking for Claude Code\u2026");
  const actions = h("div.ready-actions");
  const error = h("div.err");
  const card = h("div.ready-card.claude-card",
    h("div.ready-head",
      h("div.ready-title", h("div.label", "No key needed"), h("h3", "Claude Code (local)"), text),
      pill),
    actions, error,
    h("div.hint", "MakingRest runs the unmodified Claude Code program on this computer, with the account you set up in it: a Claude plan, an API key, or a cloud provider. Claude Code keeps its own credentials and MakingRest does not read them. MakingRest is not made or endorsed by Anthropic."));
  /** Counts what was asked for, so a late answer does not replace a newer one. */
  let sequence = 0;
  let lookUntil = 0;
  let shown = "";

  function render(s: ClaudeSetup) {
    clear(text, message(s), s.version ? ` Version ${s.version}.` : null);
    pill.className = `pill ${PILL[s.state][0]}`;
    clear(pill, PILL[s.state][1]);
    // The buttons stay as they are while nothing changes, so they can be pressed.
    const now = `${s.state} ${s.working}`;
    if (now !== shown) {
      shown = now;
      clear(actions, buttons(s));
    }
    if (s.state === "ready") {
      if (lookUntil) toast("Claude Code is ready");
      lookUntil = 0;
    } else if (s.working || Date.now() < lookUntil) {
      const mine = sequence;
      window.setTimeout(() => {
        if (mine === sequence && card.isConnected) void ask(api.claudeStatus);
      }, POLL_MS);
    }
  }

  async function ask(step: () => Promise<ClaudeSetup>) {
    const mine = ++sequence;
    try {
      const status = await step();
      if (mine !== sequence) return;
      clear(error);
      render(status);
    } catch (e) {
      if (mine !== sequence) return;
      lookUntil = 0;
      const status = await api.claudeStatus().catch(() => null);
      if (mine !== sequence) return;
      shown = "";
      if (status) render(status);
      else {
        pill.className = "pill missing";
        clear(pill, PILL.unknown[1]);
        clear(text, "Could not look for Claude Code.");
        clear(actions, refresh());
      }
      clear(error, errorText(e));
    }
  }

  /** Runs `step` once, with the buttons gone until it answers. */
  function press(note: string, step: () => Promise<ClaudeSetup>) {
    shown = "";
    clear(error);
    clear(actions);
    clear(text, note);
    void ask(step);
  }

  const refresh = () => h("button.btn.btn-line", { type: "button", onclick: () => press("Looking for Claude Code\u2026", api.claudeStatus) }, "Refresh status");

  function buttons(s: ClaudeSetup): HTMLElement[] {
    const open = (label: string, step: ClaudeStep) => h("button.btn.btn-dark", { type: "button", onclick: () => {
      lookUntil = Date.now() + LOOK_FOR_MS;
      press("Opening a terminal\u2026", () => api.claudeSetup(step));
    } }, label);
    if (s.working) return [refresh()];
    switch (s.state) {
      case "not_installed": return [open("Install Claude Code", "install"), refresh()];
      case "not_signed_in": return [open("Sign in", "sign_in"), refresh()];
      case "unknown": return [open("Update Claude Code", "install"), refresh()];
      case "ready": return [refresh()];
    }
  }

  void ask(api.claudeStatus);
  return card;
}
