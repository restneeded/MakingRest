// Readable names for model specs. The raw provider:model text only shows in Advanced.
import type { ClaudeState, Provider } from "./api";

export interface ModelChoice { spec: string; name: string; note: string; }

/** Models worth offering even before anything is configured. */
export const KNOWN: ModelChoice[] = [
  { spec: "openrouter:google/gemma-4-31b-it:free", name: "Gemma 4 31B", note: "free, through OpenRouter" },
  { spec: "openrouter:minimax/minimax-m4", name: "MiniMax M4", note: "through OpenRouter" },
  { spec: "venice:qwen-4-max", name: "Qwen 4 Max", note: "through Venice" },
  { spec: "venice:venice-uncensored-1-2", name: "Venice Uncensored 1.2", note: "through Venice" },
];

/** Servers on this computer. Their key is optional. */
export const LOCAL = ["ollama", "lmstudio", "vllm", "llamacpp"];

/** Runs through the Claude Code program here, so it needs a setup and no key. */
export const CLAUDE = "claude-agent";
let claudeState: ClaudeState | null = null;

/** Keeps what the app last said of Claude Code. True when that is news. */
export function setClaudeState(state: ClaudeState): boolean {
  const news = state !== claudeState;
  claudeState = state;
  return news;
}

function words(id: string): string {
  const last = id.split("/").pop() || id;
  return last
    .replace(/[-_]+/g, " ")
    .replace(/\b([a-z])/g, (m) => m.toUpperCase())
    .replace(/\bGpt\b/g, "GPT")
    .replace(/(\d) (\d)/g, "$1.$2");
}

export function providerOf(spec: string): string {
  return spec.split(":")[0];
}

/** A readable name and a short note for any spec. */
export function describe(spec: string, providers: Provider[]): ModelChoice {
  const known = KNOWN.find((k) => k.spec === spec);
  if (known) return known;
  if (spec === "fake") return { spec, name: "Practice model", note: "scripted, no provider" };
  const name = providerOf(spec);
  const model = spec.slice(name.length + 1);
  if (name === CLAUDE) return { spec, name: /claude/.test(model) ? words(model.replace(/^.*?(?=claude)/, "")) : `Claude ${words(model)}`.trim(), note: "through Claude Code" };
  const about = providers.find((p) => p.name === name)?.about || name;
  return { spec, name: words(model) || spec, note: `through ${about}` };
}

/** Known models first, then suggestions, without repeats. */
export function choices(suggestions: string[], providers: Provider[], extra: (string | null | undefined)[] = []): ModelChoice[] {
  const specs = [...KNOWN.map((k) => k.spec), ...suggestions, ...extra.filter((x): x is string => !!x)];
  return [...new Set(specs)].map((s) => describe(s, providers));
}

/** Empty when the model is ready, otherwise a plain sentence about what is missing. */
export function keyProblem(spec: string, providers: Provider[]): string {
  if (!spec || spec === "fake") return "";
  const p = providers.find((x) => x.name === providerOf(spec));
  if (!p) return `MakingRest does not know the provider ${providerOf(spec)}.`;
  // Before the app has said, or when it could not tell, the run itself finds out.
  if (p.name === CLAUDE) return !claudeState || claudeState === "ready" || claudeState === "unknown" ? "" : "Set up Claude Code in Settings, Keys first.";
  if (p.key_source === "missing" && !LOCAL.includes(p.name)) return `Add your ${p.about} key in Settings first.`;
  return "";
}

export function label(c: ModelChoice, providers: Provider[]): string {
  const missing = keyProblem(c.spec, providers) ? (providerOf(c.spec) === CLAUDE ? ", setup needed" : ", key needed") : "";
  return `${c.name} (${c.note}${missing})`;
}
