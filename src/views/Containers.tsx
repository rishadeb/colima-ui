import { useState } from "react";
import { Activity, List, Play, RefreshCw, RotateCw, ScrollText, Square, Trash2 } from "lucide-react";

import { api, type Container, type ContainerAction, type Snapshot, type Stats } from "../api";
import { Card, Dot, EmptyState, Pill } from "../ui";
import ContainerLogs from "./ContainerLogs";
import StatsView from "./Stats";

export type ContainersView = "list" | "stats";

/** (label, flex-grow weight) — cells share the width left after the actions column. */
const COLS: [string, number][] = [
  ["Name", 3],
  ["Image", 3],
  ["Status", 2],
  ["Ports", 2],
];

const PROGRESS: Record<ContainerAction, string> = {
  start: "Starting…",
  stop: "Stopping…",
  restart: "Restarting…",
  remove: "Removing…",
};

interface Props {
  snap: Snapshot;
  view: ContainersView;
  setView: (v: ContainersView) => void;
  showAll: boolean;
  toggleShowAll: () => void;
  busy: Record<string, ContainerAction>;
  stats: Record<string, Stats>;
  onAction: (c: Container, action: ContainerAction) => void;
}

export default function Containers({ snap, view, setView, showAll, toggleShowAll, busy, stats, onAction }: Props) {
  const [logsFor, setLogsFor] = useState<Container | null>(null);
  const containers = snap.containers;

  if (logsFor) {
    // Keep showing the logs even if the container disappears from the list.
    const live = containers.find((c) => c.id === logsFor.id);
    return <ContainerLogs container={live ?? logsFor} running={live?.running ?? false} onBack={() => setLogsFor(null)} />;
  }

  const running = containers.filter((c) => c.running);
  const stopped = containers.length - running.length;
  const summary = showAll ? `${running.length} running · ${stopped} stopped` : `${running.length} running`;

  let body;
  if (snap.containers_error) {
    body = <EmptyState title="Containers unavailable" detail={snap.containers_error} />;
  } else if (view === "stats") {
    body =
      running.length === 0 ? (
        <EmptyState title="No running containers" detail="Stats are shown for running containers only." />
      ) : (
        <StatsView containers={running} stats={stats} />
      );
  } else if (containers.length === 0) {
    body = (
      <EmptyState
        title={showAll ? "No containers" : "No running containers"}
        detail={
          <>
            Start one with <code>docker run …</code> and it will appear here.
          </>
        }
      />
    );
  } else {
    body = (
      <Card className="table">
        <div className="trow head">
          {COLS.map(([label, grow]) => (
            <div key={label} className="cell" style={{ flexGrow: grow }}>
              {label}
            </div>
          ))}
          <div className="actions" />
        </div>
        {containers.map((c) => (
          <Row key={c.id} c={c} pending={busy[c.id]} onAction={onAction} onLogs={() => setLogsFor(c)} />
        ))}
      </Card>
    );
  }

  return (
    <>
      <div className="row">
        <h1 className="heading">Containers</h1>
        {!snap.containers_error && <span className="hint">{summary}</span>}
        <div className="spacer" />
        <div className="row gap-4">
          <Pill active={view === "list"} onClick={() => setView("list")}>
            <List size={14} />
            List
          </Pill>
          <Pill active={view === "stats"} onClick={() => setView("stats")}>
            <Activity size={14} />
            Stats
          </Pill>
        </div>
        {view === "list" && (
          <Pill active={showAll} onClick={toggleShowAll}>
            Show stopped
          </Pill>
        )}
        <button className="btn" onClick={() => api.refresh()}>
          <RefreshCw size={14} />
          Refresh
        </button>
      </div>
      {body}
    </>
  );
}

function Row({
  c,
  pending,
  onAction,
  onLogs,
}: {
  c: Container;
  pending: ContainerAction | undefined;
  onAction: (c: Container, action: ContainerAction) => void;
  onLogs: () => void;
}) {
  const logs = (
    <button className="btn small" onClick={onLogs} title="View logs">
      <ScrollText size={12} />
      Logs
    </button>
  );

  const btn = (action: ContainerAction, label: string, Icon: typeof Play) => (
    <button className="btn small" onClick={() => onAction(c, action)}>
      <Icon size={12} />
      {label}
    </button>
  );

  return (
    <div
      className="trow body clickable"
      onClick={(e) => {
        // Buttons handle their own clicks; don't hijack text selection either.
        if ((e.target as HTMLElement).closest("button")) return;
        if (window.getSelection()?.toString()) return;
        onLogs();
      }}
      title={`View logs for ${c.name}`}
    >
      <div className="cell" style={{ flexGrow: COLS[0][1] }}>
        <div className="cname">
          <Dot on={c.running} />
          <div className="cname-text">
            <span className={`name link-like truncate${c.running ? "" : " dim"}`}>{c.name}</span>
            <span className="mono small dim truncate selectable">{c.short_id}</span>
          </div>
        </div>
      </div>
      <div className="cell" style={{ flexGrow: COLS[1][1] }} title={c.image}>
        {c.image}
      </div>
      <div className="cell dim" style={{ flexGrow: COLS[2][1] }} title={c.status}>
        {c.status}
      </div>
      <div className={`cell mono small${c.ports ? "" : " dim"}`} style={{ flexGrow: COLS[3][1] }} title={c.ports}>
        {c.ports || "—"}
      </div>
      <div className="actions">
        {pending ? (
          <>
            <span className="hint">{PROGRESS[pending]}</span>
            {logs}
          </>
        ) : c.running ? (
          <>
            {logs}
            {btn("stop", "Stop", Square)}
            {btn("restart", "Restart", RotateCw)}
            {btn("remove", "Remove", Trash2)}
          </>
        ) : (
          <>
            {logs}
            {btn("start", "Start", Play)}
            {btn("remove", "Remove", Trash2)}
          </>
        )}
      </div>
    </div>
  );
}
