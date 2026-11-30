// Small reusable widgets. Styling lives in styles.css.

import { useState, type ReactNode } from "react";

/** Filled dot = running, hollow ring = stopped. */
export function Dot({ on, size = 8 }: { on: boolean; size?: number }) {
  return <span className={`dot${on ? " on" : ""}`} style={{ width: size, height: size }} />;
}

export function Card({
  title,
  action,
  className = "",
  children,
}: {
  title?: string;
  action?: ReactNode;
  className?: string;
  children?: ReactNode;
}) {
  return (
    <section className={`card ${className}`}>
      {(title || action) && (
        <div className="row" style={{ justifyContent: "space-between" }}>
          {title && <div className="card-title">{title}</div>}
          {action}
        </div>
      )}
      {children}
    </section>
  );
}

export function Stat({ label, value }: { label: string; value: ReactNode }) {
  return (
    <div className="card stat">
      <div className="card-title">{label}</div>
      <div className="stat-value truncate">{value}</div>
    </div>
  );
}

export function Kv({ k, v, link = false }: { k: string; v: ReactNode; link?: boolean }) {
  return (
    <div className="kv">
      <div className="kv-key">{k}</div>
      <div className={`kv-value truncate selectable${link ? " link" : ""}`} title={typeof v === "string" ? v : undefined}>
        {v}
      </div>
    </div>
  );
}

/** Horizontal meter. Any non-zero value gets at least a sliver. */
export function Bar({ fraction }: { fraction: number }) {
  const f = Number.isFinite(fraction) ? Math.min(1, Math.max(0, fraction)) : 0;
  return (
    <div className="bar">
      <div className="bar-fill" style={{ width: `${f * 100}%`, minWidth: f > 0 ? 3 : 0 }} />
    </div>
  );
}

export function EmptyState({ title, detail }: { title: string; detail: ReactNode }) {
  return (
    <Card className="empty">
      <div className="empty-title">{title}</div>
      <div className="paragraph">{detail}</div>
    </Card>
  );
}

export function Pill({
  active,
  onClick,
  disabled,
  children,
}: {
  active: boolean;
  onClick: () => void;
  disabled?: boolean;
  children: ReactNode;
}) {
  return (
    <button className={`pill${active ? " active" : ""}`} onClick={onClick} disabled={disabled}>
      {children}
    </button>
  );
}

/** Inline confirmation for a prune: explains what goes, offers the wider
 *  variant as a checkbox, and runs `onPrune(option)`. */
export function PrunePanel({
  title,
  description,
  optionLabel,
  optionHint,
  onPrune,
  onClose,
}: {
  title: string;
  description: ReactNode;
  optionLabel: string;
  optionHint: string;
  onPrune: (option: boolean) => Promise<void>;
  onClose: () => void;
}) {
  const [option, setOption] = useState(false);
  const [running, setRunning] = useState(false);

  const prune = async () => {
    setRunning(true);
    try {
      await onPrune(option);
      onClose();
    } finally {
      setRunning(false);
    }
  };

  return (
    <Card className="prune">
      <div className="card-title">{title}</div>
      <p className="paragraph">{description}</p>
      <label className="check">
        <input type="checkbox" checked={option} disabled={running} onChange={(e) => setOption(e.target.checked)} />
        <span>
          <span className="setting-label">{optionLabel}</span>
          <span className="paragraph">{optionHint}</span>
        </span>
      </label>
      <div className="row" style={{ justifyContent: "flex-end", gap: 8 }}>
        <button className="btn" onClick={onClose} disabled={running}>
          Cancel
        </button>
        <button className="btn danger" onClick={prune} disabled={running}>
          {running ? "Pruning…" : "Prune"}
        </button>
      </div>
    </Card>
  );
}
