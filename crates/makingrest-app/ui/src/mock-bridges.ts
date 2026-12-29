// The named bridge commands of the ?mock=1 preview: a list in memory, checked by the same
// rules as the backend's `BridgeCatalog::validate`.
import type { NamedBridge } from "./api";

/** What each command is called with, as api.ts sends it. */
interface Args { id: string; entry: NamedBridge; }

const within = (value: number, min: number, max: number) => Number.isInteger(value) && value >= min && value <= max;

/** The backend's failure for this entry, or null when it can be saved. */
function invalid({ id, name, config }: NamedBridge): string | null {
  const catalog = (message: string, fix: string) => `BridgeCatalogInvalid: ${message} (fix: ${fix})`;
  const bridge = (message: string, fix: string) => `BridgeConfigInvalid: bridge \`${id}\`: ${message} (fix: ${fix})`;
  if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(id)) {
    return catalog(`the bridge id \`${id}\` is not a safe slug`, "use lowercase letters, digits, '-' or '_', starting with a letter or digit");
  }
  if (!name.trim()) return catalog(`the bridge \`${id}\` has no name`, "give the bridge a name");
  const { executable, timeout_ms, max_message_bytes } = config;
  if (!/^([a-z]:[\\/]|\\\\[^\\])/i.test(executable)) {
    return bridge(`the bridge executable \`${executable}\` is not an absolute path`, "give the full path to the bridge program");
  }
  if (/\.(bat|cmd)$/i.test(executable)) {
    return bridge(`the bridge executable \`${executable}\` is a batch file`, "point to the bridge program itself");
  }
  if (!within(timeout_ms, 1, 300_000)) {
    return bridge(`a bridge timeout of ${timeout_ms} ms is out of range`, "use a timeout from 1 to 300000 ms");
  }
  if (!within(max_message_bytes, 4096, 67_108_864)) {
    return bridge(`a bridge message limit of ${max_message_bytes} bytes is out of range`, "use a message limit from 4096 to 67108864 bytes");
  }
  return null;
}

/** The bridge commands by name. Like Tauri, they copy what goes in and out and fail with text. */
export function mockBridges(): Record<string, (args: Args) => NamedBridge[]> {
  let bridges: NamedBridge[] = [];
  return {
    bridge_catalog_list: () => structuredClone(bridges),
    bridge_catalog_save: ({ entry }) => {
      const problem = invalid(entry);
      if (problem) throw problem;
      const index = bridges.findIndex((b) => b.id === entry.id);
      bridges = index < 0 ? [...bridges, structuredClone(entry)] : bridges.with(index, structuredClone(entry));
      return structuredClone(bridges);
    },
    bridge_catalog_remove: ({ id }) => {
      if (!bridges.some((b) => b.id === id)) throw `there is no bridge with the id \`${id}\``;
      bridges = bridges.filter((b) => b.id !== id);
      return structuredClone(bridges);
    },
  };
}
