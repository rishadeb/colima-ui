// Live per-container resource meters (CPU, memory, disk I/O, network I/O).

import { formatBytes, type Container, type Stats } from "../api";
import { Bar, Card, Dot } from "../ui";

/** I/O bars are relative to the busiest container, but never to less than
 *  this, so a container idling at a few bytes/s doesn't show a full bar. */
const IO_SCALE_FLOOR = 1024 * 1024; // 1 MiB/s

function Metric({ label, fraction, value }: { label: string; fraction: number; value: string }) {
  return (
    <div className="metric">
      <div className="metric-label">{label}</div>
      <div style={{ flex: 1, minWidth: 0 }}>
        <Bar fraction={fraction} />
      </div>
      <div className="metric-value truncate">{value}</div>
    </div>
  );
}

export default function StatsView({ containers, stats }: { containers: Container[]; stats: Record<string, Stats> }) {
  const all = Object.values(stats);
  const scale = (pick: (s: Stats) => number | null) =>
    all.reduce((max, s) => Math.max(max, pick(s) ?? 0), IO_SCALE_FLOOR);
  const diskScale = scale((s) => s.blk_rate);
  const netScale = scale((s) => s.net_rate);

  return (
    <>
      <p className="paragraph">
        Updated every 2 s. CPU 100% = one core. Memory excludes reclaimable page cache. I/O bars are relative to the
        busiest container (min {formatBytes(IO_SCALE_FLOOR)}/s).
      </p>
      <div className="stat-cards">
        {containers.map((c) => {
          const s = stats[c.id];
          return (
            <Card key={c.id} className="stat-card">
              <div className="row" style={{ gap: 8 }}>
                <Dot on />
                <span className="stat-card-name truncate">{c.name}</span>
                <span className="small dim truncate" style={{ flex: 1 }}>
                  {c.image}
                </span>
                {s && <span className="hint">{s.pids} pids</span>}
              </div>
              {!s ? (
                <p className="paragraph">Collecting…</p>
              ) : (
                <>
                  <Metric label="CPU" fraction={s.cpu_fraction} value={s.cpu_label} />
                  <Metric label="Memory" fraction={s.mem_fraction} value={s.mem_label} />
                  <Metric label="Disk I/O" fraction={(s.blk_rate ?? 0) / diskScale} value={s.blk_label} />
                  <Metric label="Net I/O" fraction={(s.net_rate ?? 0) / netScale} value={s.net_label} />
                </>
              )}
            </Card>
          );
        })}
      </div>
    </>
  );
}
