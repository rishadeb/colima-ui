// Live `docker logs -f` for one container.

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ArrowDown, ArrowLeft, Clock, RotateCw, Search, Trash2, WrapText } from "lucide-react";

import { api, errorText, type Container, type LogLine } from "../api";
import { Dot, Pill } from "../ui";

/** Lines kept in the view; older ones are dropped. */
const MAX_LINES = 10_000;
const TAILS: { label: string; value: number | null }[] = [
  { label: "Last 100", value: 100 },
  { label: "Last 500", value: 500 },
  { label: "Last 1,000", value: 1000 },
  { label: "Last 5,000", value: 5000 },
  { label: "All", value: null },
];

type Status = "connecting" | "streaming" | "ended" | "error";
type Row = LogLine & { key: number };

interface Props {
  container: Container;
  /** Whether the container is running right now (from the latest snapshot). */
  running: boolean;
  onBack: () => void;
}

export default function ContainerLogs({ container, running, onBack }: Props) {
  const [rows, setRows] = useState<Row[]>([]);
  const [status, setStatus] = useState<Status>("connecting");
  const [error, setError] = useState<string | null>(null);
  const [tail, setTail] = useState<number | null>(500);
  const [epoch, setEpoch] = useState(0); // bump to reconnect
  const [follow, setFollow] = useState(true);
  const [showTs, setShowTs] = useState(false);
  const [wrap, setWrap] = useState(true);
  const [filter, setFilter] = useState("");
  const nextKey = useRef(0);
  /** Key of the first line since connecting or Clear; earlier keys were dropped. */
  const baseKey = useRef(0);
  const box = useRef<HTMLDivElement>(null);

  // One stream per (container, tail, reconnect). Cleanup stops it.
  useEffect(() => {
    let cancelled = false;
    let session: number | null = null;
    setRows([]);
    baseKey.current = nextKey.current;
    setError(null);
    setStatus("connecting");
    setFollow(true);

    api
      .startContainerLogs(container.id, tail, (ev) => {
        if (cancelled) return;
        if (ev.kind === "lines") {
          setStatus("streaming");
          setRows((prev) => {
            const added = ev.lines.map((l) => ({ ...l, key: nextKey.current++ }));
            const next = prev.concat(added);
            return next.length <= MAX_LINES ? next : next.slice(next.length - MAX_LINES);
          });
        } else {
          setStatus(ev.error ? "error" : "ended");
          setError(ev.error);
        }
      })
      .then((s) => {
        if (cancelled) {
          api.stopContainerLogs(s);
        } else {
          session = s;
          setStatus((st) => (st === "connecting" ? "streaming" : st));
        }
      })
      .catch((e) => {
        if (cancelled) return;
        setStatus("error");
        setError(errorText(e));
      });

    return () => {
      cancelled = true;
      if (session !== null) api.stopContainerLogs(session);
    };
  }, [container.id, tail, epoch]);

  // Esc goes back to the list.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !(e.target instanceof HTMLInputElement && e.target.value)) onBack();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onBack]);

  const dropped = rows.length ? rows[0].key - baseKey.current : 0;
  const clear = () => {
    baseKey.current = nextKey.current;
    setRows([]);
  };

  const q = filter.trim().toLowerCase();
  const shown = q ? rows.filter((r) => r.text.toLowerCase().includes(q)) : rows;

  // Stick to the bottom while following.
  useLayoutEffect(() => {
    if (follow && box.current) box.current.scrollTop = box.current.scrollHeight;
  }, [shown.length, follow, wrap, showTs]);

  // Scrolling up pauses following; scrolling back to the bottom resumes it.
  const onScroll = () => {
    const el = box.current;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
    if (atBottom !== follow) setFollow(atBottom);
  };

  const statusText =
    status === "connecting"
      ? "Connecting…"
      : status === "streaming"
        ? running
          ? "Live"
          : "Showing saved output"
        : status === "ended"
          ? running
            ? "Stream ended"
            : "Container stopped · stream ended"
          : "Stream failed";

  return (
    <>
      <div className="row">
        <button className="btn icon" aria-label="Back to containers" title="Back (Esc)" onClick={onBack}>
          <ArrowLeft size={15} />
        </button>
        <Dot on={running} />
        <h1 className="heading truncate" style={{ minWidth: 0, flexShrink: 1 }} title={container.name}>
          {container.name}
        </h1>
        <span className="hint truncate" style={{ flexShrink: 1 }}>
          {container.image} · <span className="mono">{container.short_id}</span>
        </span>
        <div className="spacer" />
        <span className={`live${status === "streaming" && running ? " on" : ""}`}>{statusText}</span>
        {(status === "ended" || status === "error") && (
          <button className="btn" onClick={() => setEpoch((e) => e + 1)}>
            <RotateCw size={14} />
            Reconnect
          </button>
        )}
      </div>

      <div className="row" style={{ flexWrap: "wrap", gap: 8 }}>
        <select
          className="select"
          value={tail === null ? "all" : String(tail)}
          onChange={(e) => setTail(e.target.value === "all" ? null : Number(e.target.value))}
          aria-label="History to load"
        >
          {TAILS.map((t) => (
            <option key={t.label} value={t.value === null ? "all" : String(t.value)}>
              {t.label}
            </option>
          ))}
        </select>
        <label className="search">
          <Search size={13} />
          <input
            type="search"
            placeholder="Filter lines"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            spellCheck={false}
          />
        </label>
        {q && (
          <span className="hint">
            {shown.length} of {rows.length} lines
          </span>
        )}
        <div className="spacer" />
        <Pill active={showTs} onClick={() => setShowTs(!showTs)}>
          <Clock size={13} />
          Timestamps
        </Pill>
        <Pill active={wrap} onClick={() => setWrap(!wrap)}>
          <WrapText size={13} />
          Wrap
        </Pill>
        <Pill active={follow} onClick={() => setFollow(!follow)}>
          <ArrowDown size={13} />
          Follow
        </Pill>
        <button className="btn" onClick={clear} disabled={rows.length === 0}>
          <Trash2 size={14} />
          Clear
        </button>
      </div>

      {error && <div className="banner error inline selectable">{error}</div>}

      <div ref={box} className={`terminal logview selectable${wrap ? "" : " nowrap"}`} onScroll={onScroll}>
        {dropped > 0 && <div className="placeholder">… {dropped.toLocaleString()} older lines not shown</div>}
        {rows.length === 0 ? (
          <div className="placeholder">
            {status === "connecting" ? "Loading logs…" : status === "error" ? "No output." : "No output yet."}
          </div>
        ) : (
          shown.map((r) => (
            <div key={r.key} className={lineClass(r)}>
              {showTs && r.timestamp && (
                <span className="ts" title={r.timestamp}>
                  {formatTime(r.timestamp)}{" "}
                </span>
              )}
              {r.text}
            </div>
          ))
        )}
      </div>
      <p className="paragraph">
        Lines are coloured by the level they state (errors red, warnings amber); a bar on the left marks stderr,
        which many programs use for all their logging. Scroll up to pause following; scroll to the bottom to resume. Up to{" "}
        {MAX_LINES.toLocaleString()} lines are kept.
      </p>
    </>
  );
}

// Severity as written in the line. Bare level words must be upper case
// ("ERROR:", "WARNING") so prose like "an error page" isn't flagged;
// key=value, JSON and bracketed forms match any case.
const ERROR_WORD = /\b(ERROR|FATAL|PANIC|CRITICAL|CRIT|EMERG|ALERT|SEVERE)\b/;
const ERROR_FIELD =
  /\blevel=["']?(error|fatal|panic|crit(ical)?)\b|"(level|severity)"\s*:\s*"(error|fatal|panic|crit(ical)?)"|\[(error|fatal|crit|alert|emerg)\]/i;
const WARN_WORD = /\b(WARN|WARNING)\b/;
const WARN_FIELD = /\blevel=["']?warn(ing)?\b|"(level|severity)"\s*:\s*"warn(ing)?"|\[warn(ing)?\]/i;

export function lineLevel(text: string): "error" | "warn" | null {
  if (ERROR_WORD.test(text) || ERROR_FIELD.test(text)) return "error";
  if (WARN_WORD.test(text) || WARN_FIELD.test(text)) return "warn";
  return null;
}

function lineClass(r: LogLine): string | undefined {
  const classes = [r.stream === "stderr" ? "stderr" : "", lineLevel(r.text) ?? ""].filter(Boolean);
  return classes.length ? classes.join(" ") : undefined;
}

/** "2026-11-30T23:24:28.123456789Z" → local "23:24:28.123". WebKit can't
 *  parse more than millisecond precision, so the fraction is trimmed first. */
function formatTime(ts: string): string {
  const d = new Date(ts.replace(/(\.\d{3})\d+/, "$1"));
  if (Number.isNaN(d.getTime())) return ts;
  const ms = String(d.getMilliseconds()).padStart(3, "0");
  return `${d.toLocaleTimeString([], { hour12: false })}.${ms}`;
}
