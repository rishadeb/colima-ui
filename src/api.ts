// Typed wrappers around the Rust commands and events (src-tauri/src/main.rs).

import { Channel, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type Action = "start" | "stop" | "restart";
export type ContainerAction = "start" | "stop" | "restart" | "remove";

export interface Profile {
  name: string;
  status: string;
  arch: string;
  cpus: number;
  memory: number;
  disk: number;
  runtime: string;
  address: string | null;
}

export interface Status {
  driver: string;
  mount_type: string;
  docker_socket: string | null;
  containerd_socket: string | null;
  ip_address: string | null;
}

export interface Mount {
  location: string;
  writable: boolean;
}

export interface VmConfig {
  cpu: number;
  memory: number;
  disk: number;
  vm_type: string;
  mount_type: string;
  runtime: string;
  kubernetes: boolean;
  mounts: Mount[];
}

export interface Container {
  id: string;
  name: string;
  short_id: string;
  image: string;
  state: string;
  status: string;
  ports: string;
  running: boolean;
}

export interface Snapshot {
  /** False until the first refresh has finished. */
  loaded: boolean;
  profiles: Profile[];
  selected: string | null;
  status: Status | null;
  config: VmConfig | null;
  config_path: string | null;
  containers: Container[];
  containers_error: string | null;
  error: string | null;
  busy: Action | null;
}

export interface Stats {
  cpu_fraction: number;
  cpu_label: string;
  mem_fraction: number;
  mem_label: string;
  blk_rate: number | null;
  blk_label: string;
  net_rate: number | null;
  net_label: string;
  pids: number;
}

export interface Image {
  id: string;
  short_id: string;
  repository: string;
  tag: string;
  /** What to delete: `repo:tag`, or the id when untagged. */
  reference: string;
  /** Unix seconds. */
  created: number;
  size: number;
  size_label: string;
  /** Containers (running or stopped) created from this image. */
  used_by: string[];
}

export interface Volume {
  name: string;
  driver: string;
  mountpoint: string;
  /** RFC 3339. */
  created_at: string;
  anonymous: boolean;
  compose_project: string | null;
  /** Only present when listed with sizes. */
  size: number | null;
  size_label: string | null;
  /** Containers (running or stopped) that mount this volume. */
  used_by: string[];
}

export interface LogLine {
  stream: "stdout" | "stderr";
  /** RFC 3339 with nanoseconds. */
  timestamp: string | null;
  text: string;
}

export type LogEvent =
  | { kind: "lines"; lines: LogLine[] }
  /** The container stopped (`error: null`) or the stream failed. */
  | { kind: "end"; error: string | null };

export interface ActionDone {
  action: Action;
  error: string | null;
}

export const api = {
  getSnapshot: () => invoke<Snapshot>("get_snapshot"),
  refresh: () => invoke<void>("refresh"),
  selectProfile: (name: string) => invoke<void>("select_profile", { name }),
  setShowAll: (showAll: boolean) => invoke<void>("set_show_all", { showAll }),
  setStatsActive: (active: boolean) => invoke<void>("set_stats_active", { active }),
  runAction: (action: Action) => invoke<void>("run_action", { action }),
  containerAction: (id: string, action: ContainerAction) =>
    invoke<void>("container_action", { id, action }),
  listImages: () => invoke<Image[]>("list_images"),
  /** Resolves to a summary of what was untagged / deleted. */
  removeImage: (reference: string) => invoke<string>("remove_image", { reference }),
  /** Resolves to a summary line. */
  pruneImages: (all: boolean) => invoke<string>("prune_images", { all }),
  /** `withSizes` makes the daemon measure every volume, which can be slow. */
  listVolumes: (withSizes: boolean) => invoke<Volume[]>("list_volumes", { withSizes }),
  removeVolume: (name: string) => invoke<void>("remove_volume", { name }),
  /** Resolves to a summary line. */
  pruneVolumes: (includeNamed: boolean) => invoke<string>("prune_volumes", { includeNamed }),
  /** Streams logs into `onEvent`; resolves to a session id for stopContainerLogs.
   *  `tail` = lines of history first, `null` for all. */
  startContainerLogs: (id: string, tail: number | null, onEvent: (e: LogEvent) => void) => {
    const channel = new Channel<LogEvent>();
    channel.onmessage = onEvent;
    return invoke<number>("start_container_logs", { id, tail, onEvent: channel });
  },
  stopContainerLogs: (session: number) => invoke<void>("stop_container_logs", { session }),
  /** Resolves to the path written. */
  saveConfig: (config: VmConfig) => invoke<string>("save_config", { config }),
  hostCpus: () => invoke<number>("host_cpus"),
};

export const events = {
  snapshot: (cb: (s: Snapshot) => void): Promise<UnlistenFn> =>
    listen<Snapshot>("snapshot", (e) => cb(e.payload)),
  log: (cb: (line: string) => void): Promise<UnlistenFn> =>
    listen<string>("log", (e) => cb(e.payload)),
  stats: (cb: (s: Record<string, Stats>) => void): Promise<UnlistenFn> =>
    listen<Record<string, Stats>>("stats", (e) => cb(e.payload)),
  actionDone: (cb: (d: ActionDone) => void): Promise<UnlistenFn> =>
    listen<ActionDone>("action-done", (e) => cb(e.payload)),
};

/** Errors from commands arrive as plain strings. */
export function errorText(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
}

export function gib(bytes: number): string {
  const g = bytes / 1024 ** 3;
  return Number.isInteger(g) ? `${g} GiB` : `${g.toFixed(1)} GiB`;
}

export function formatBytes(bytes: number): string {
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let v = Math.max(0, bytes);
  let unit = 0;
  while (v >= 1024 && unit < units.length - 1) {
    v /= 1024;
    unit++;
  }
  if (unit === 0) return `${Math.round(v)} B`;
  return `${v >= 100 ? Math.round(v) : v.toFixed(1)} ${units[unit]}`;
}

const RELATIVE = new Intl.RelativeTimeFormat("en", { numeric: "auto" });
const STEPS: [Intl.RelativeTimeFormatUnit, number][] = [
  ["year", 365 * 24 * 3600],
  ["month", 30 * 24 * 3600],
  ["week", 7 * 24 * 3600],
  ["day", 24 * 3600],
  ["hour", 3600],
  ["minute", 60],
];

/** Unix seconds → "3 weeks ago". */
export function timeAgo(unixSeconds: number): string {
  if (!unixSeconds) return "—";
  const delta = unixSeconds - Date.now() / 1000;
  for (const [unit, secs] of STEPS) {
    if (Math.abs(delta) >= secs) return RELATIVE.format(Math.round(delta / secs), unit);
  }
  return "just now";
}

export function sameConfig(a: VmConfig | null, b: VmConfig | null): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

export function isRunning(p: Profile | undefined | null): boolean {
  return p?.status.toLowerCase() === "running";
}
