import { AgentStatus, api, ReadinessItem, ReadinessReport } from "../api";
import { clear, errorText, h, toast } from "../dom";

// The Settings "Ready to use" card and the DMA helper connection card. Both load on
// their own so the rest of the Defaults tab never waits for probes or a network answer.

export interface ReadinessCard {
  el: HTMLElement;
  refresh: () => void;
}

const STATE_TEXT: Record<ReadinessItem["state"], string> = {
  ready: "Ready",
  missing: "Missing",
  stale: "Stale",
  unavailable: "Unavailable",
};

function pillClass(state: ReadinessItem["state"]): string {
  if (state === "ready") return "pill ok";
  if (state === "missing" || state === "stale") return "pill missing";
  return "pill plain";
}

function scrollToDmaHelper() {
  const card = document.querySelector(".dma-helper-card");
  card?.scrollIntoView({ behavior: "smooth", block: "center" });
  card?.querySelector<HTMLInputElement>("input")?.focus();
}

export function readinessCard(): ReadinessCard {
  const box = h("div.ready-card");
  let sequence = 0;

  async function load() {
    const mine = ++sequence;
    clear(box, h("div.ready-checking", h("span.ready-dot"), h("span.hint", "Checking every tool and service\u2026")));
    try {
      const report = await api.readiness();
      if (mine !== sequence) return;
      render(report);
    } catch (e) {
      if (mine !== sequence) return;
      clear(box,
        h("div.notice.err", errorText(e)),
        h("div.ready-actions", h("button.btn.btn-line", { type: "button", onclick: load }, "Check again")));
    }
  }

  function render(report: ReadinessReport) {
    const pill = h(`span.${report.ready ? "pill ok" : "pill missing"}`, report.ready ? "Ready" : "Needs attention");
    clear(box,
      h("div.ready-head",
        h("div.ready-title",
          h("div.label", "System check"),
          h("h3", "Ready to use"),
          h("div.hint", report.summary)),
        h("div.ready-actions", pill,
          h("button.btn.btn-line", { type: "button", onclick: load }, "Check again"))),
      h("div.ready-list", report.items.map((item) => itemRow(item))),
      h("div.hint", `Checked ${new Date(report.checked_at_ms).toLocaleTimeString([], { hour: "numeric", minute: "2-digit", second: "2-digit" })}. Optional hardware shows as unavailable until it is connected.`));
  }

  function itemRow(item: ReadinessItem): HTMLElement {
    const action = item.action;
    let actionButton: HTMLElement | null = null;
    if (item.state !== "ready" && action === "pair") {
      actionButton = h("button.btn.btn-line.btn-small", { type: "button", onclick: scrollToDmaHelper }, "Open DMA helper");
    }
    return h(`div.ready-item${item.state === "ready" ? "" : ".attention"}`,
      h("div.ready-item-head",
        h("span", { class: pillClass(item.state) }, STATE_TEXT[item.state]),
        h("span.set-title", item.title),
        item.version ? h("span.mono.mute.ready-version", item.version) : null,
        item.required ? null : h("span.ready-opt", "optional")),
      h("div.hint.ready-detail", item.detail),
      item.fix ? h("div.ready-fix", h("span.label", "Fix"), h("span", item.fix)) : null,
      actionButton ? h("div.ready-item-action", actionButton) : null);
  }

  load();
  return { el: box, refresh: load };
}

/** Pairing that is being started. Starting again would replace its code, so callers share it. */
let starting: { endpoint: string; code: Promise<string> } | null = null;

function startPairing(endpoint: string): Promise<string> {
  if (starting?.endpoint === endpoint) return starting.code;
  const mine = { endpoint, code: api.agentPairStart(endpoint).then((r) => r.code) };
  starting = mine;
  const done = () => { if (starting === mine) starting = null; };
  mine.code.then(done, done);
  return mine.code;
}

export function dmaHelperCard(onChange?: () => void): HTMLElement {
  const savedEndpoint = localStorage.getItem("dma-endpoint") || "";
  const endpoint = h("input.mono", {
    type: "text",
    value: savedEndpoint,
    placeholder: "192.168.1.20:43655",
    autocomplete: "off",
    spellcheck: "false",
    oninput: (e: Event) => localStorage.setItem("dma-endpoint", (e.target as HTMLInputElement).value.trim()),
  }) as HTMLInputElement;
  const pill = h("span.pill.plain", "Checking");
  const status = h("div.hint", "Checking the DMA helper\u2026");
  const fix = h("div.ready-fix");
  const codeBox = h("div.hint.mono.dma-code");
  const card = h("div.card.dma-helper-card");
  let sequence = 0;
  let codeShown = false;

  const endpointValue = () => endpoint.value.trim();

  function say(...content: (Node | string)[]) {
    codeShown = false;
    clear(codeBox, ...content);
  }

  function showCode(code: string) {
    pill.className = "pill plain";
    clear(pill, "Pairing");
    clear(status, "The DMA helper is running and waiting to be paired.");
    clear(fix);
    say(`Pair code ${code} \u2014 compare this on the game PC, then press Confirm here. If the game PC asks, press Enter there too.`);
    codeShown = true;
  }

  async function refresh(mayPair = true) {
    const mine = ++sequence;
    clear(pill, "Checking");
    pill.className = "pill plain";
    clear(status, "Checking the DMA helper\u2026");
    clear(fix);
    try {
      const st = await api.agentStatus(endpointValue() || undefined);
      if (mine !== sequence) return;
      if (st.status === "awaiting_pairing") await showPairing(st, mine, mayPair);
      else render(st);
    } catch (e) {
      if (mine !== sequence) return;
      pill.className = "pill missing";
      clear(pill, "Not reachable");
      clear(status, "");
      clear(fix, errorText(e));
    }
  }

  // A helper has no code until this side starts pairing, so a waiting one is asked for it.
  async function showPairing(st: AgentStatus, mine: number, mayPair: boolean) {
    if (st.pair_code) { showCode(st.pair_code); return; }
    if (codeShown) say();
    pill.className = "pill missing";
    clear(pill, "Not paired");
    if (st.identity_changed) {
      clear(status, "The helper at this address is not the one you paired before.");
      clear(fix, h("span.label", "Fix"), h("span", "If you reinstalled the helper, press Pair and compare the six digits."));
      return;
    }
    if (!mayPair) {
      clear(status, "The DMA helper is running and waiting to be paired. Press Pair to get a code.");
      return;
    }
    clear(status, "The DMA helper is running. Getting its pair code\u2026");
    try {
      const code = await startPairing(st.endpoint || endpointValue());
      if (mine === sequence) showCode(code);
    } catch (e) {
      if (mine !== sequence) return;
      clear(status, "The DMA helper is running and waiting to be paired.");
      say(h("span.err", errorText(e)));
    }
  }

  function render(st: AgentStatus) {
    if (codeShown) say();
    if (st.paired && st.reachable) {
      pill.className = "pill ok";
      clear(pill, "Connected");
      clear(status, `DMA helper ${st.agent_version || "?"} reachable at ${st.endpoint || endpointValue() || "?"} (device ${st.device_id || "?"}). Ready for DMA runs.`);
      clear(fix);
      return;
    }
    if (st.paired) {
      pill.className = "pill missing";
      clear(pill, st.status === "stale" ? "Update needed" : "Unreachable");
      clear(status, `Paired to ${st.device_id || "the game PC"} at ${st.endpoint || endpointValue() || "?"}, but not reachable: ${st.failure?.message || st.status || "no answer"}.`);
      if (st.fix || st.failure?.fix) clear(fix, h("span.label", "Fix"), h("span", st.fix || st.failure?.fix));
      return;
    }
    pill.className = "pill missing";
    clear(pill, "Not paired");
    clear(status, st.status === "unreachable"
      ? `No DMA helper is paired yet: ${st.failure?.message || "no answer"}.`
      : "No DMA helper is paired yet. Copy the helper to the game PC, run it there, then pair below.");
    const hint = st.fix || st.failure?.fix;
    if (hint) clear(fix, h("span.label", "Fix"), h("span", hint));
  }

  const withBusy = async (button: HTMLButtonElement, text: string, run: () => Promise<void>) => {
    const was = button.textContent;
    button.setAttribute("disabled", "");
    button.textContent = text;
    try {
      await run();
    } catch (e) {
      say(h("span.err", errorText(e)));
    } finally {
      button.removeAttribute("disabled");
      button.textContent = was;
    }
  };

  const copyBtn = h("button.btn.btn-line", {
    type: "button",
    onclick: () => {
      const button = copyBtn as HTMLButtonElement;
      void withBusy(button, "Copying\u2026", async () => {
        const r = await api.agentCopy("");
        say(`Copied to ${r.path} (${r.version}, sha256 ${String(r.sha256).slice(0, 16)}\u2026)`);
        toast("DMA helper copied to your Desktop");
        onChange?.();
      });
    },
  }, "Copy helper to Desktop");
  const checkBtn = h("button.btn.btn-line", { type: "button", onclick: () => void refresh() }, "Check");
  const pairBtn = h("button.btn.btn-line", {
    type: "button",
    onclick: () => {
      const button = pairBtn as HTMLButtonElement;
      void withBusy(button, "Starting\u2026", async () => {
        const ep = endpointValue();
        if (!ep) { say(h("span.err", "Type the game PC address first, such as 192.168.1.20:43655.")); return; }
        const mine = ++sequence; // a check still running must not start pairing again
        const code = await startPairing(ep);
        if (mine === sequence) showCode(code);
      });
    },
  }, "Pair");
  const confirmBtn = h("button.btn.btn-dark", {
    type: "button",
    onclick: () => {
      const button = confirmBtn as HTMLButtonElement;
      void withBusy(button, "Confirming\u2026", async () => {
        const ep = endpointValue();
        if (!ep) { say(h("span.err", "Type the game PC address first.")); return; }
        const r = await api.agentPairConfirm(ep);
        say(`Paired with ${r.device_id} at ${r.endpoint}.`);
        toast("DMA helper paired");
        await refresh();
        onChange?.();
      });
    },
  }, "Confirm");
  const unpairBtn = h("button.btn.btn-quiet", {
    type: "button",
    onclick: () => {
      const button = unpairBtn as HTMLButtonElement;
      void withBusy(button, "Unpairing\u2026", async () => {
        await api.agentUnpair(endpointValue() || undefined);
        say("Unpaired.");
        await refresh(false); // it was just unpaired on purpose
        onChange?.();
      });
    },
  }, "Unpair");

  clear(card,
    h("div.card-head", h("h3", "DMA helper connection"), pill),
    h("div.card-pad.stack.dma-body",
      h("p.hint", "The helper runs on the game PC. Copy it over, run it there, allow it through the firewall, then pair using the six digits shown on both screens. The game PC address is the host and port the helper prints when it starts."),
      h("div.field",
        h("div.label", "Game PC address"),
        h("div.inline", endpoint, copyBtn, checkBtn),
        h("div.hint", "For example 192.168.1.20:43655. Copying puts the helper on your Desktop for a USB drive.")),
      h("div.inline.dma-actions", pairBtn, confirmBtn, unpairBtn),
      status, fix, codeBox,
      h("div.hint", "If you prefer not to run the helper, set [dma] transport = \"card_hid\" with a capture card and Arduino HID.")),
  );
  refresh();
  return card;
}
