// Docker volumes: list, remove one, or prune unused ones.

import { useCallback, useEffect, useRef, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { Eraser, RefreshCw, Search, Trash2 } from "lucide-react";

import { api, errorText, timeAgo, type Snapshot, type Volume } from "../api";
import { Card, EmptyState, PrunePanel } from "../ui";

const COLS: [string, number][] = [
  ["Name", 5],
  ["Driver", 1.2],
  ["Created", 2],
  ["Size", 1.5],
  ["Used by", 2.5],
];

interface Props {
  snap: Snapshot;
  pushLog: (...lines: string[]) => void;
  setError: (e: string | null) => void;
  setNotice: (n: string | null) => void;
}

export default function Volumes({ snap, pushLog, setError, setNotice }: Props) {
  const [volumes, setVolumes] = useState<Volume[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [filter, setFilter] = useState("");
  const [removing, setRemoving] = useState<Set<string>>(new Set());
  const [pruneOpen, setPruneOpen] = useState(false);
  const [measuring, setMeasuring] = useState(false);
  /** Sizes from the last measured listing; kept across quick polls. */
  const sizes = useRef(new Map<string, string>());
  const inFlight = useRef(false);

  const load = useCallback(async (withSizes: boolean) => {
    if (inFlight.current && !withSizes) return;
    inFlight.current = true;
    if (withSizes) setMeasuring(true);
    try {
      const list = await api.listVolumes(withSizes);
      if (withSizes) {
        sizes.current = new Map(list.flatMap((v) => (v.size_label ? [[v.name, v.size_label] as const] : [])));
      }
      setVolumes(list);
      setLoadError(null);
    } catch (e) {
      setVolumes(null);
      setLoadError(errorText(e));
    } finally {
      inFlight.current = false;
      if (withSizes) setMeasuring(false);
    }
  }, []);

  // Measure once on open; afterwards re-list cheaply on every backend refresh.
  useEffect(() => {
    load(true);
  }, [load]);
  const first = useRef(true);
  useEffect(() => {
    if (first.current) {
      first.current = false;
      return;
    }
    load(false);
  }, [snap, load]);

  const remove = async (v: Volume) => {
    const inUse = v.used_by.length > 0;
    const ok = await ask(
      inUse
        ? `It is used by ${v.used_by.join(", ")}, so Docker will refuse until those containers are removed.`
        : "All data in the volume is deleted. This cannot be undone.",
      { title: `Remove volume “${shortName(v)}”?`, kind: "warning", okLabel: "Remove", cancelLabel: "Cancel" },
    );
    if (!ok) return;

    setRemoving((s) => new Set(s).add(v.name));
    pushLog(`$ docker volume rm ${v.name}`);
    try {
      await api.removeVolume(v.name);
      pushLog(`✓ removed volume ${v.name}`);
    } catch (e) {
      pushLog(`✗ ${errorText(e)}`);
      setError(`Failed to remove volume “${shortName(v)}”: ${errorText(e)}`);
    } finally {
      setRemoving((s) => {
        const next = new Set(s);
        next.delete(v.name);
        return next;
      });
      load(false);
    }
  };

  const prune = async (includeNamed: boolean) => {
    pushLog(`$ docker volume prune -f${includeNamed ? " --all" : ""}`);
    try {
      const summary = await api.pruneVolumes(includeNamed);
      pushLog(`✓ ${summary}`);
      setError(null);
      setNotice(`Volumes: ${summary}.`);
    } catch (e) {
      pushLog(`✗ ${errorText(e)}`);
      setError(`Volume prune failed: ${errorText(e)}`);
    }
    await load(true);
  };

  const q = filter.trim().toLowerCase();
  const shown = (volumes ?? []).filter(
    (v) => !q || `${v.name} ${v.compose_project ?? ""} ${v.used_by.join(" ")}`.toLowerCase().includes(q),
  );
  const unused = (volumes ?? []).filter((v) => v.used_by.length === 0);

  let body;
  if (loadError) {
    body = <EmptyState title="Volumes unavailable" detail={loadError} />;
  } else if (volumes === null) {
    body = <p className="paragraph">Loading volumes…</p>;
  } else if (volumes.length === 0) {
    body = (
      <EmptyState
        title="No volumes"
        detail={
          <>
            Create one with <code>docker volume create …</code> or <code>docker run -v name:/path …</code>.
          </>
        }
      />
    );
  } else if (shown.length === 0) {
    body = <EmptyState title="No matches" detail={`No volume matches “${filter}”.`} />;
  } else {
    body = (
      <Card className="table">
        <div className="trow head">
          {COLS.map(([label, grow]) => (
            <div key={label} className="cell" style={{ flexGrow: grow }}>
              {label}
            </div>
          ))}
          <div className="actions narrow" />
        </div>
        {shown.map((v) => (
          <div key={v.name} className="trow body">
            <div className="cell" style={{ flexGrow: COLS[0][1] }} title={`${v.name}\n${v.mountpoint}`}>
              <span className={`selectable${v.anonymous ? " mono small dim" : ""}`}>{shortName(v)}</span>
              {v.anonymous && <span className="badge">anonymous</span>}
              {v.compose_project && <span className="badge">{v.compose_project}</span>}
            </div>
            <div className="cell dim" style={{ flexGrow: COLS[1][1] }}>
              {v.driver}
            </div>
            <div
              className="cell dim"
              style={{ flexGrow: COLS[2][1] }}
              title={v.created_at ? new Date(v.created_at).toLocaleString() : undefined}
            >
              {v.created_at ? timeAgo(Date.parse(v.created_at) / 1000) : "—"}
            </div>
            <div className="cell" style={{ flexGrow: COLS[3][1] }}>
              {sizes.current.get(v.name) ?? <span className="dim">{measuring ? "…" : "—"}</span>}
            </div>
            <div
              className={`cell small${v.used_by.length ? "" : " dim"}`}
              style={{ flexGrow: COLS[4][1] }}
              title={v.used_by.join(", ")}
            >
              {v.used_by.length ? v.used_by.join(", ") : "unused"}
            </div>
            <div className="actions narrow">
              {removing.has(v.name) ? (
                <span className="hint">Removing…</span>
              ) : (
                <button className="btn small" onClick={() => remove(v)}>
                  <Trash2 size={12} />
                  Remove
                </button>
              )}
            </div>
          </div>
        ))}
      </Card>
    );
  }

  return (
    <>
      <div className="row">
        <h1 className="heading">Volumes</h1>
        {volumes && (
          <span className="hint">
            {volumes.length} {volumes.length === 1 ? "volume" : "volumes"} · {unused.length} unused
          </span>
        )}
        <div className="spacer" />
        {volumes && volumes.length > 0 && (
          <label className="search">
            <Search size={13} />
            <input
              type="search"
              placeholder="Filter"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              spellCheck={false}
            />
          </label>
        )}
        <button className="btn" onClick={() => load(true)} disabled={measuring}>
          <RefreshCw size={14} />
          Refresh
        </button>
        <button className="btn" onClick={() => setPruneOpen(true)} disabled={!volumes || pruneOpen}>
          <Eraser size={14} />
          Prune…
        </button>
      </div>
      {pruneOpen && (
        <PrunePanel
          title="Prune volumes"
          description="Removes volumes that no container (running or stopped) uses. Their data is deleted and cannot be recovered."
          optionLabel="Include named volumes"
          optionHint="Off: only anonymous volumes (docker volume prune). On: every unused volume, including named ones such as database data (docker volume prune --all)."
          onPrune={prune}
          onClose={() => setPruneOpen(false)}
        />
      )}
      {body}
    </>
  );
}

/** Anonymous volumes have 64-hex-digit names; show them like short ids. */
function shortName(v: Volume): string {
  return v.anonymous && /^[0-9a-f]{64}$/.test(v.name) ? v.name.slice(0, 12) : v.name;
}
