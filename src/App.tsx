// Root view: mirrors backend state from events and holds UI-only state
// (page, theme, settings draft, logs, banners).

import { useCallback, useEffect, useRef, useState } from "react";
import { ask, open } from "@tauri-apps/plugin-dialog";
import {
  Container as ContainerIcon,
  HardDrive,
  Info,
  Layers,
  LayoutDashboard,
  Moon,
  Play,
  RefreshCw,
  RotateCw,
  ScrollText,
  Settings as SettingsIcon,
  Square,
  Sun,
  TriangleAlert,
  X,
} from "lucide-react";

import {
  api,
  errorText,
  events,
  isRunning,
  sameConfig,
  type Action,
  type Container,
  type ContainerAction,
  type Snapshot,
  type Stats,
  type VmConfig,
} from "./api";
import { Dot, Pill } from "./ui";
import Dashboard from "./views/Dashboard";
import Containers, { type ContainersView } from "./views/Containers";
import Images from "./views/Images";
import Settings from "./views/Settings";
import Volumes from "./views/Volumes";
import Logs from "./views/Logs";

type Page = "dashboard" | "containers" | "images" | "volumes" | "settings" | "logs";

const PAGES: { id: Page; label: string; icon: typeof LayoutDashboard }[] = [
  { id: "dashboard", label: "Dashboard", icon: LayoutDashboard },
  { id: "containers", label: "Containers", icon: ContainerIcon },
  { id: "images", label: "Images", icon: Layers },
  { id: "volumes", label: "Volumes", icon: HardDrive },
  { id: "settings", label: "Settings", icon: SettingsIcon },
  { id: "logs", label: "Logs", icon: ScrollText },
];

const MAX_LOG_LINES = 2000;

const PROGRESS: Record<Action, string> = {
  start: "Starting…",
  stop: "Stopping…",
  restart: "Restarting…",
};

export default function App() {
  const [snap, setSnap] = useState<Snapshot | null>(null);
  const [page, setPage] = useState<Page>("dashboard");
  const [dark, setDark] = useState(() => localStorage.getItem("theme") !== "light");
  const [draft, setDraftState] = useState<VmConfig | null>(null);
  const [logs, setLogs] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [dismissedListError, setDismissedListError] = useState<string | null>(null);
  const [containerBusy, setContainerBusy] = useState<Record<string, ContainerAction>>({});
  const [containersView, setContainersView] = useState<ContainersView>("list");
  const [showAll, setShowAll] = useState(false);
  const [stats, setStats] = useState<Record<string, Stats>>({});
  const [hidden, setHidden] = useState(document.hidden);
  const [hostCpus, setHostCpus] = useState(16);

  // Refs let event handlers see current values without re-subscribing.
  const draftRef = useRef<VmConfig | null>(null);
  const configRef = useRef<VmConfig | null>(null);
  const selectedRef = useRef<string | null>(null);

  const setDraft = useCallback((d: VmConfig | null) => {
    draftRef.current = d;
    setDraftState(d);
  }, []);

  const pushLog = useCallback((...lines: string[]) => {
    setLogs((prev) => {
      const next = prev.concat(lines);
      return next.length > MAX_LOG_LINES ? next.slice(next.length - MAX_LOG_LINES) : next;
    });
  }, []);

  const applySnapshot = useCallback(
    (s: Snapshot) => {
      if (!s.loaded) return;
      // Keep unsaved edits; only reset the draft when it was in sync with disk
      // (or the profile changed).
      const profileChanged = s.selected !== selectedRef.current;
      if (profileChanged || draftRef.current === null || sameConfig(draftRef.current, configRef.current)) {
        setDraft(s.config);
      }
      configRef.current = s.config;
      selectedRef.current = s.selected;
      setSnap(s);
    },
    [setDraft],
  );

  // ------------------------------------------------------------ subscriptions

  useEffect(() => {
    const subs = [
      events.snapshot(applySnapshot),
      events.log((line) => pushLog(line)),
      events.stats(setStats),
      events.actionDone((d) => d.error && setError(d.error)),
    ];
    api.getSnapshot().then(applySnapshot);
    api.hostCpus().then(setHostCpus);
    return () => subs.forEach((p) => p.then((unlisten) => unlisten()));
  }, [applySnapshot, pushLog]);

  useEffect(() => {
    const onVisibility = () => setHidden(document.hidden);
    document.addEventListener("visibilitychange", onVisibility);
    return () => document.removeEventListener("visibilitychange", onVisibility);
  }, []);

  useEffect(() => {
    document.documentElement.classList.toggle("light", !dark);
    localStorage.setItem("theme", dark ? "dark" : "light");
  }, [dark]);

  // Stats are sampled only while their view is on screen.
  const statsActive = page === "containers" && containersView === "stats" && !hidden;
  useEffect(() => {
    if (statsActive) setStats({});
    api.setStatsActive(statsActive);
  }, [statsActive]);

  // ------------------------------------------------------------------ actions

  const current = snap?.profiles.find((p) => p.name === snap.selected);
  const running = isRunning(current);
  const busy = snap?.busy ?? null;

  const runAction = useCallback(
    (action: Action) => {
      if (busy) return;
      setError(null);
      setNotice(null);
      api.runAction(action).catch((e) => setError(errorText(e)));
    },
    [busy],
  );

  const selectProfile = (name: string) => {
    if (name === snap?.selected) return;
    selectedRef.current = name;
    configRef.current = null;
    setDraft(null);
    setContainerBusy({});
    setStats({});
    setSnap((s) => s && { ...s, selected: name, status: null, config: null, containers: [], containers_error: null });
    api.selectProfile(name);
  };

  const containerAction = async (c: Container, action: ContainerAction) => {
    if (containerBusy[c.id]) return;
    if (action === "remove") {
      const ok = await ask(
        "A running container is killed first. This cannot be undone. Named and anonymous volumes are kept.",
        { title: `Remove container “${c.name}”?`, kind: "warning", okLabel: "Remove", cancelLabel: "Cancel" },
      );
      if (!ok) return;
    }
    setContainerBusy((b) => ({ ...b, [c.id]: action }));
    pushLog(`$ docker ${action} ${c.name}`);
    try {
      await api.containerAction(c.id, action);
      pushLog(`✓ ${action} ${c.name}`);
    } catch (e) {
      pushLog(`✗ ${errorText(e)}`);
      setError(`Failed to ${action} “${c.name}”: ${errorText(e)}`);
    } finally {
      setContainerBusy(({ [c.id]: _, ...rest }) => rest);
    }
  };

  const saveSettings = async (restart: boolean) => {
    if (!draft || busy) return;
    const saved = draft;
    try {
      const path = await api.saveConfig(saved);
      configRef.current = saved;
      setSnap((s) => s && { ...s, config: saved });
      pushLog(`Saved ${path}`);
      if (restart) {
        runAction("restart");
      } else {
        setError(null);
        setNotice(running ? "Saved. Restart the VM to apply changes." : "Saved. Changes apply on next start.");
      }
    } catch (e) {
      setError(`Failed to save config: ${errorText(e)}`);
    }
  };

  const addMount = async () => {
    const picked = await open({ directory: true, multiple: true, title: "Mount" });
    if (!picked) return;
    const paths = Array.isArray(picked) ? picked : [picked];
    const d = draftRef.current;
    if (!d) return;
    const mounts = [...d.mounts];
    for (const location of paths) {
      if (!mounts.some((m) => m.location === location)) mounts.push({ location, writable: true });
    }
    setDraft({ ...d, mounts });
  };

  const toggleShowAll = () => {
    const next = !showAll;
    setShowAll(next);
    api.setShowAll(next);
  };

  // ------------------------------------------------------------------ render

  const listError = snap?.error && snap.error !== dismissedListError ? snap.error : null;
  const banner = error
    ? { text: error, isError: true }
    : listError
      ? { text: listError, isError: true }
      : notice
        ? { text: notice, isError: false }
        : null;

  const statusLabel = busy ? PROGRESS[busy] : current ? current.status : snap?.loaded ? "No VM" : "Loading…";

  return (
    <div className="app">
      <aside className="sidebar">
        <div className="sidebar-top" data-tauri-drag-region />
        <div className="brand" data-tauri-drag-region>
          <Dot on={running} size={10} />
          Colima
        </div>
        {PAGES.map(({ id, label, icon: Icon }) => (
          <button
            key={id}
            className={`nav-item${page === id ? " active" : ""}`}
            onClick={() => setPage(id)}
          >
            <Icon size={15} />
            {label}
          </button>
        ))}
        <div className="spacer" data-tauri-drag-region />
        <button className="btn" onClick={() => setDark(!dark)}>
          {dark ? <Sun size={14} /> : <Moon size={14} />}
          {dark ? "Light mode" : "Dark mode"}
        </button>
      </aside>

      <main className="main">
        <header className="header" data-tauri-drag-region>
          <div className="row gap-4" style={{ minWidth: 0, overflow: "hidden" }}>
            {snap?.profiles.map((p) => (
              <Pill key={p.name} active={snap.selected === p.name} onClick={() => selectProfile(p.name)}>
                {p.name}
              </Pill>
            ))}
          </div>
          <div className="header-status">
            <Dot on={running} />
            {statusLabel}
          </div>
          <div className="spacer" data-tauri-drag-region />
          <button className="btn" onClick={() => api.refresh()}>
            <RefreshCw size={14} />
            Refresh
          </button>
          {running ? (
            <>
              <button className="btn" disabled={!!busy} onClick={() => runAction("restart")}>
                <RotateCw size={14} />
                Restart
              </button>
              <button className="btn primary" disabled={!!busy} onClick={() => runAction("stop")}>
                <Square size={12} fill="currentColor" />
                Stop
              </button>
            </>
          ) : (
            <button
              className="btn primary"
              disabled={!!busy || !snap?.loaded}
              onClick={() => runAction("start")}
            >
              <Play size={13} fill="currentColor" />
              {current || !snap?.loaded ? "Start" : "Create & start"}
            </button>
          )}
        </header>

        {banner && (
          <div className={`banner${banner.isError ? " error" : ""}`}>
            {banner.isError ? <TriangleAlert size={16} /> : <Info size={16} />}
            <div className="banner-text selectable">{banner.text}</div>
            <button
              className="dismiss"
              aria-label="Dismiss"
              onClick={() => {
                setError(null);
                setNotice(null);
                setDismissedListError(snap?.error ?? null);
              }}
            >
              <X size={14} />
            </button>
          </div>
        )}

        <div className="page">
          <div className="page-inner">
            {!snap?.loaded ? (
              <p className="paragraph">Loading Colima status…</p>
            ) : page === "dashboard" ? (
              <Dashboard snap={snap} profile={current} />
            ) : page === "containers" ? (
              <Containers
                snap={snap}
                view={containersView}
                setView={setContainersView}
                showAll={showAll}
                toggleShowAll={toggleShowAll}
                busy={containerBusy}
                stats={stats}
                onAction={containerAction}
              />
            ) : page === "images" ? (
              <Images snap={snap} pushLog={pushLog} setError={setError} setNotice={setNotice} />
            ) : page === "volumes" ? (
              <Volumes snap={snap} pushLog={pushLog} setError={setError} setNotice={setNotice} />
            ) : page === "settings" ? (
              <Settings
                snap={snap}
                draft={draft}
                setDraft={setDraft}
                running={running}
                busy={!!busy}
                hostCpus={hostCpus}
                onSave={saveSettings}
                onAddMount={addMount}
              />
            ) : (
              <Logs logs={logs} onClear={() => setLogs([])} />
            )}
          </div>
        </div>
      </main>
    </div>
  );
}
