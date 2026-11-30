// Images in the VM's Docker daemon: one row per tag, like `docker images`.

import { useCallback, useEffect, useRef, useState } from "react";
import { ask } from "@tauri-apps/plugin-dialog";
import { Eraser, RefreshCw, Search, Trash2 } from "lucide-react";

import { api, errorText, timeAgo, type Image, type Snapshot } from "../api";
import { Card, EmptyState, PrunePanel } from "../ui";

const COLS: [string, number][] = [
  ["Repository", 4],
  ["Tag", 2],
  ["Image ID", 2],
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

export default function Images({ snap, pushLog, setError, setNotice }: Props) {
  const [images, setImages] = useState<Image[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [filter, setFilter] = useState("");
  const [removing, setRemoving] = useState<Set<string>>(new Set());
  const [pruneOpen, setPruneOpen] = useState(false);
  const inFlight = useRef(false);

  const load = useCallback(async () => {
    if (inFlight.current) return;
    inFlight.current = true;
    try {
      setImages(await api.listImages());
      setLoadError(null);
    } catch (e) {
      setImages(null);
      setLoadError(errorText(e));
    } finally {
      inFlight.current = false;
    }
  }, []);

  // Re-list on every backend refresh (5 s) while this page is open, so
  // `docker pull` / `docker rmi` from a terminal show up too.
  useEffect(() => {
    load();
  }, [snap, load]);

  const remove = async (img: Image) => {
    const label = img.tag === "<none>" ? `untagged image ${img.short_id}` : img.reference;
    const inUse = img.used_by.length > 0;
    const ok = await ask(
      img.tag === "<none>"
        ? "The image and its unused layers are deleted. This cannot be undone."
        : "The tag is removed. The image itself is deleted only if no other tag points to it. " +
            (inUse ? `It is used by ${img.used_by.join(", ")}, so Docker will refuse if this is its last tag.` : ""),
      { title: `Delete ${label}?`, kind: "warning", okLabel: "Delete", cancelLabel: "Cancel" },
    );
    if (!ok) return;

    setRemoving((s) => new Set(s).add(img.reference));
    pushLog(`$ docker rmi ${img.tag === "<none>" ? img.short_id : img.reference}`);
    try {
      pushLog(`✓ ${await api.removeImage(img.reference)}`);
    } catch (e) {
      pushLog(`✗ ${errorText(e)}`);
      setError(`Failed to delete ${label}: ${errorText(e)}`);
    } finally {
      setRemoving((s) => {
        const next = new Set(s);
        next.delete(img.reference);
        return next;
      });
      load();
    }
  };

  const prune = async (all: boolean) => {
    pushLog(`$ docker image prune -f${all ? " --all" : ""}`);
    try {
      const summary = await api.pruneImages(all);
      pushLog(`✓ ${summary}`);
      setError(null);
      setNotice(`Images: ${summary}.`);
    } catch (e) {
      pushLog(`✗ ${errorText(e)}`);
      setError(`Image prune failed: ${errorText(e)}`);
    }
    await load();
  };

  const q = filter.trim().toLowerCase();
  const shown = (images ?? []).filter(
    (i) => !q || `${i.repository}:${i.tag} ${i.short_id} ${i.used_by.join(" ")}`.toLowerCase().includes(q),
  );
  // Several tags can point at one image.
  const imageCount = new Set((images ?? []).map((i) => i.id)).size;

  let body;
  if (loadError) {
    body = <EmptyState title="Images unavailable" detail={loadError} />;
  } else if (images === null) {
    body = <p className="paragraph">Loading images…</p>;
  } else if (images.length === 0) {
    body = (
      <EmptyState
        title="No images"
        detail={
          <>
            Pull one with <code>docker pull …</code> and it will appear here.
          </>
        }
      />
    );
  } else if (shown.length === 0) {
    body = <EmptyState title="No matches" detail={`No image matches “${filter}”.`} />;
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
        {shown.map((img) => {
          const untagged = img.repository === "<none>" || img.tag === "<none>";
          return (
            <div key={`${img.id}|${img.reference}`} className="trow body">
              <div className={`cell${untagged ? " dim" : ""}`} style={{ flexGrow: COLS[0][1] }} title={img.repository}>
                {img.repository}
              </div>
              <div className={`cell${untagged ? " dim" : ""}`} style={{ flexGrow: COLS[1][1] }} title={img.tag}>
                {img.tag}
              </div>
              <div className="cell mono small dim selectable" style={{ flexGrow: COLS[2][1] }} title={img.id}>
                {img.short_id}
              </div>
              <div
                className="cell dim"
                style={{ flexGrow: COLS[3][1] }}
                title={img.created ? new Date(img.created * 1000).toLocaleString() : undefined}
              >
                {timeAgo(img.created)}
              </div>
              <div className="cell" style={{ flexGrow: COLS[4][1] }}>
                {img.size_label}
              </div>
              <div
                className={`cell small${img.used_by.length ? "" : " dim"}`}
                style={{ flexGrow: COLS[5][1] }}
                title={img.used_by.join(", ")}
              >
                {img.used_by.length ? img.used_by.join(", ") : "—"}
              </div>
              <div className="actions narrow">
                {removing.has(img.reference) ? (
                  <span className="hint">Deleting…</span>
                ) : (
                  <button className="btn small" onClick={() => remove(img)}>
                    <Trash2 size={12} />
                    Delete
                  </button>
                )}
              </div>
            </div>
          );
        })}
      </Card>
    );
  }

  return (
    <>
      <div className="row">
        <h1 className="heading">Images</h1>
        {images && (
          <span className="hint">
            {imageCount} {imageCount === 1 ? "image" : "images"}
          </span>
        )}
        <div className="spacer" />
        {images && images.length > 0 && (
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
        <button className="btn" onClick={load}>
          <RefreshCw size={14} />
          Refresh
        </button>
        <button className="btn" onClick={() => setPruneOpen(true)} disabled={!images || pruneOpen}>
          <Eraser size={14} />
          Prune…
        </button>
      </div>
      {pruneOpen && (
        <PrunePanel
          title="Prune images"
          description="Removes images that no container (running or stopped) uses. They can be pulled again later."
          optionLabel="All unused images"
          optionHint="Off: only dangling images, i.e. untagged leftovers from rebuilds (docker image prune). On: every image without a container, tagged or not (docker image prune --all)."
          onPrune={prune}
          onClose={() => setPruneOpen(false)}
        />
      )}
      {body}
    </>
  );
}
