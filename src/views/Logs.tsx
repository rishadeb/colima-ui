import { useEffect, useRef } from "react";
import { Trash2 } from "lucide-react";

export default function Logs({ logs, onClear }: { logs: string[]; onClear: () => void }) {
  const end = useRef<HTMLDivElement>(null);

  // Follow new output, like a terminal.
  useEffect(() => {
    end.current?.scrollIntoView({ block: "end" });
  }, [logs.length]);

  return (
    <>
      <div className="row">
        <h1 className="heading">Logs</h1>
        <div className="spacer" />
        <button className="btn" onClick={onClear} disabled={logs.length === 0}>
          <Trash2 size={14} />
          Clear
        </button>
      </div>
      <div className="terminal selectable">
        {logs.length === 0 ? (
          <div className="placeholder">Output from start / stop / restart will appear here.</div>
        ) : (
          logs.map((line, i) => (
            // Commands and successes in terminal green, like a shell prompt.
            <div key={i} className={line.startsWith("$ ") || line.startsWith("✓") ? "green" : undefined}>
              {line}
            </div>
          ))
        )}
        <div ref={end} />
      </div>
    </>
  );
}
