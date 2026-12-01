//! Application state and the background work around it.
//!
//! The backend owns the polling so the window and the menu-bar tray always
//! agree, even while the window is hidden. Two background threads do the work:
//!
//! * the **refresh** thread re-reads profiles, status, config and containers
//!   every 5 s (or right away when woken) and emits a `snapshot` event;
//! * the **stats** thread samples container stats every 2 s, but only while
//!   the frontend says the stats view is visible, and emits a `stats` event.
//!
//! Locks are never held across CLI or socket calls.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, Manager};

use crate::colima::{self, Action, Profile, Status, VmConfig};
use crate::docker::{self, Container, ContainerAction, ContainerStats, StatsSample};
use crate::tray;

const POLL_INTERVAL: Duration = Duration::from_secs(5);
const STATS_INTERVAL: Duration = Duration::from_secs(2);

/// Everything the UI and the tray render from. Emitted as the `snapshot` event.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Snapshot {
    /// False until the first refresh has finished.
    pub loaded: bool,
    pub profiles: Vec<Profile>,
    pub selected: Option<String>,
    pub status: Option<Status>,
    /// Config as it is on disk.
    pub config: Option<VmConfig>,
    pub config_path: Option<String>,
    pub containers: Vec<ContainerView>,
    /// Why `containers` couldn't be loaded (VM stopped, not docker runtime, …).
    pub containers_error: Option<String>,
    /// Why the last refresh failed (e.g. `colima` not installed).
    pub error: Option<String>,
    /// The VM action currently running, if any.
    pub busy: Option<Action>,
    #[serde(skip)]
    socket: Option<PathBuf>,
}

impl Snapshot {
    pub fn current(&self) -> Option<&Profile> {
        let name = self.selected.as_ref()?;
        self.profiles.iter().find(|p| &p.name == name)
    }

    pub fn is_running(&self) -> bool {
        self.current().is_some_and(Profile::is_running)
    }
}

/// A container with its display helpers pre-computed.
#[derive(Debug, Clone, Serialize)]
pub struct ContainerView {
    pub id: String,
    pub name: String,
    pub short_id: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub ports: String,
    pub running: bool,
}

impl From<&Container> for ContainerView {
    fn from(c: &Container) -> Self {
        Self {
            id: c.id.clone(),
            name: c.name(),
            short_id: c.short_id(),
            image: c.image.clone(),
            state: c.state.clone(),
            status: c.status.clone(),
            ports: c.ports_label(),
            running: c.is_running(),
        }
    }
}

/// Stats ready for display. Emitted per container id as the `stats` event.
#[derive(Debug, Clone, Serialize)]
pub struct StatsView {
    pub cpu_fraction: f32,
    pub cpu_label: String,
    pub mem_fraction: f32,
    pub mem_label: String,
    /// Bytes/s, for scaling the I/O bars against the busiest container.
    pub blk_rate: Option<f64>,
    pub blk_label: String,
    pub net_rate: Option<f64>,
    pub net_label: String,
    pub pids: u64,
}

impl From<&ContainerStats> for StatsView {
    fn from(s: &ContainerStats) -> Self {
        Self {
            cpu_fraction: s.cpu_fraction(),
            cpu_label: match s.cpu_percent {
                Some(p) => format!("{p:.1}% of {}%", s.online_cpus * 100),
                None => "—".into(),
            },
            mem_fraction: s.mem_fraction(),
            mem_label: format!(
                "{} / {}",
                docker::format_bytes(s.mem_used as f64),
                docker::format_bytes(s.mem_limit as f64)
            ),
            blk_rate: s.blk_rate(),
            blk_label: format!(
                "R {} · W {}",
                docker::format_rate(s.blk_read_rate),
                docker::format_rate(s.blk_write_rate)
            ),
            net_rate: s.net_rate(),
            net_label: format!(
                "↓ {} · ↑ {}",
                docker::format_rate(s.net_rx_rate),
                docker::format_rate(s.net_tx_rate)
            ),
            pids: s.pids,
        }
    }
}

/// An image row for the Images page.
#[derive(Debug, Clone, Serialize)]
pub struct ImageView {
    pub id: String,
    pub short_id: String,
    pub repository: String,
    pub tag: String,
    pub reference: String,
    /// Unix seconds.
    pub created: i64,
    pub size: u64,
    pub size_label: String,
    /// Names of containers (running or stopped) created from this image.
    pub used_by: Vec<String>,
}

/// A volume row for the Volumes page.
#[derive(Debug, Clone, Serialize)]
pub struct VolumeView {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
    /// RFC 3339.
    pub created_at: String,
    pub anonymous: bool,
    pub compose_project: Option<String>,
    /// Only when sizes were requested and the daemon computed one.
    pub size: Option<u64>,
    pub size_label: Option<String>,
    /// Containers (running or stopped) that mount this volume.
    pub used_by: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActionDone {
    pub action: Action,
    pub error: Option<String>,
}

#[derive(Default)]
struct Inner {
    /// Profile the user picked; `None` = first one listed.
    selected: Option<String>,
    show_all: bool,
    busy: Option<Action>,
    snapshot: Snapshot,
    stats_active: bool,
    /// Bumped whenever stats baselines must be discarded, so a sample taken
    /// before the reset is never stored after it.
    stats_generation: u64,
    stats_prev: HashMap<String, (StatsSample, Instant)>,
}

pub struct AppState {
    inner: Mutex<Inner>,
    refresh_tx: Sender<()>,
    stats_tx: Sender<()>,
}

impl AppState {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding the lock leaves plain data behind; keep going.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn snapshot(&self) -> Snapshot {
        self.lock().snapshot.clone()
    }

    /// Asks the refresh thread to poll now.
    pub fn request_refresh(&self) {
        let _ = self.refresh_tx.send(());
    }

    pub fn select_profile(&self, name: String) {
        {
            let mut s = self.lock();
            s.selected = Some(name);
            s.stats_prev.clear();
            s.stats_generation += 1;
        }
        self.request_refresh();
    }

    pub fn set_show_all(&self, show_all: bool) {
        self.lock().show_all = show_all;
        self.request_refresh();
    }

    pub fn set_stats_active(&self, active: bool) {
        {
            let mut s = self.lock();
            if active == s.stats_active {
                return;
            }
            s.stats_active = active;
            // Fresh baseline so the first deltas aren't measured across a long gap.
            s.stats_prev.clear();
            s.stats_generation += 1;
        }
        if active {
            let _ = self.stats_tx.send(());
        }
    }

    fn docker_socket(&self) -> Result<PathBuf, String> {
        self.lock()
            .snapshot
            .socket
            .clone()
            .ok_or_else(|| "No Colima VM selected.".to_string())
    }

    /// The Docker socket, or why Docker can't be reached right now.
    fn running_docker_socket(&self) -> Result<PathBuf, String> {
        let s = self.lock();
        let profile = s.snapshot.current().ok_or_else(|| "No Colima VM.".to_string())?;
        if !profile.is_running() {
            return Err("The VM is not running.".into());
        }
        if profile.runtime != "docker" {
            return Err("This needs the docker runtime.".into());
        }
        s.snapshot.socket.clone().ok_or_else(|| "No Colima VM selected.".to_string())
    }
}

/// Creates the state and starts the background threads.
pub fn init(app: &AppHandle) {
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let (stats_tx, stats_rx) = mpsc::channel();
    app.manage(LogSessions::default());
    app.manage(AppState {
        inner: Mutex::new(Inner::default()),
        refresh_tx: refresh_tx.clone(),
        stats_tx,
    });

    let handle = app.clone();
    std::thread::Builder::new()
        .name("refresh".into())
        .spawn(move || {
            loop {
                let forced = match refresh_rx.recv_timeout(POLL_INTERVAL) {
                    Ok(()) => true,
                    Err(RecvTimeoutError::Timeout) => false,
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                while refresh_rx.try_recv().is_ok() {} // coalesce bursts of requests
                let busy = handle.state::<AppState>().lock().busy.is_some();
                // `colima status` is slow and noisy mid-transition; wait for the action.
                if forced || !busy {
                    refresh(&handle);
                }
            }
        })
        .expect("spawn refresh thread");

    let handle = app.clone();
    std::thread::Builder::new()
        .name("stats".into())
        .spawn(move || {
            loop {
                match stats_rx.recv_timeout(STATS_INTERVAL) {
                    Ok(()) | Err(RecvTimeoutError::Timeout) => poll_stats(&handle),
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .expect("spawn stats thread");

    let _ = refresh_tx.send(()); // first refresh straight away
}

fn socket_for(profile: &str, status: Option<&Status>) -> PathBuf {
    let cfg = colima::config_path(profile);
    docker::socket_path(
        status.and_then(|s| s.docker_socket.as_deref()),
        cfg.parent().unwrap_or(&cfg),
    )
}

/// Re-reads everything for the selected profile. Runs on the refresh thread.
fn refresh(app: &AppHandle) {
    let state = app.state::<AppState>();
    let (selected, show_all) = {
        let s = state.lock();
        (s.selected.clone(), s.show_all)
    };

    let result = (|| -> anyhow::Result<Snapshot> {
        let profiles = colima::list()?;
        let name = selected
            .clone()
            .filter(|s| profiles.iter().any(|p| &p.name == s))
            .or_else(|| profiles.first().map(|p| p.name.clone()));
        let mut snap = Snapshot { selected: name.clone(), ..Default::default() };
        if let Some(n) = &name {
            let profile = profiles.iter().find(|p| &p.name == n);
            let running = profile.is_some_and(Profile::is_running);
            snap.status = if running { colima::status(n) } else { None };
            let socket = socket_for(n, snap.status.as_ref());
            let containers = if !running {
                Err("The VM is not running.".to_string())
            } else if profile.is_some_and(|p| p.runtime != "docker") {
                Err("Container listing needs the docker runtime.".to_string())
            } else {
                docker::list(&socket, show_all).map_err(|e| format!("{e:#}"))
            };
            match containers {
                Ok(mut list) => {
                    // Running first, then by name.
                    list.sort_by_key(|c| (!c.is_running(), c.name()));
                    snap.containers = list.iter().map(ContainerView::from).collect();
                }
                Err(e) => snap.containers_error = Some(e),
            }
            snap.config = colima::read_config(n).ok();
            snap.config_path = Some(colima::config_path(n).display().to_string());
            snap.socket = Some(socket);
        } else {
            snap.containers_error = Some("No Colima VM.".into());
        }
        snap.profiles = profiles;
        Ok(snap)
    })();

    let snapshot = {
        let mut s = state.lock();
        if s.selected != selected {
            // The user switched profile while we were polling; this data is stale.
            drop(s);
            state.request_refresh();
            return;
        }
        match result {
            Ok(mut snap) => {
                snap.busy = s.busy;
                s.selected = snap.selected.clone();
                s.snapshot = snap;
            }
            // Keep showing the last good data alongside the error.
            Err(e) => s.snapshot.error = Some(format!("{e:#}")),
        }
        s.snapshot.loaded = true;
        s.snapshot.clone()
    };
    publish(app, &snapshot);
}

fn publish(app: &AppHandle, snapshot: &Snapshot) {
    let _ = app.emit("snapshot", snapshot);
    tray::update(app, snapshot);
}

fn set_busy(app: &AppHandle, busy: Option<Action>) {
    let snapshot = {
        let state = app.state::<AppState>();
        let mut s = state.lock();
        s.busy = busy;
        s.snapshot.busy = busy;
        s.snapshot.clone()
    };
    publish(app, &snapshot);
}

pub fn log(app: &AppHandle, line: impl Into<String>) {
    let _ = app.emit("log", line.into());
}

/// Starts `colima <action>` for the selected profile (or `default` when there
/// is none yet) on a background thread. Used by the window and the tray.
pub fn run_action(app: &AppHandle, action: Action) -> Result<(), String> {
    let state = app.state::<AppState>();
    let profile = {
        let mut s = state.lock();
        if s.busy.is_some() {
            return Err("Another action is already running.".into());
        }
        s.busy = Some(action);
        s.snapshot.selected.clone().unwrap_or_else(|| "default".into())
    };
    set_busy(app, Some(action));

    let handle = app.clone();
    std::thread::spawn(move || {
        let sink_handle = handle.clone();
        let sink: colima::LineSink = Arc::new(move |line| log(&sink_handle, line));
        let result = colima::run_action(action, &profile, sink);
        let error = match &result {
            Ok(()) => {
                log(&handle, format!("✓ {} finished", action.verb()));
                None
            }
            Err(e) => {
                log(&handle, format!("✗ {e:#}"));
                Some(format!("{e:#} — see Logs for details"))
            }
        };
        set_busy(&handle, None);
        let _ = handle.emit("action-done", ActionDone { action, error });
        handle.state::<AppState>().request_refresh();
    });
    Ok(())
}

pub fn container_action(app: &AppHandle, id: &str, action: ContainerAction) -> Result<(), String> {
    let socket = app.state::<AppState>().docker_socket()?;
    let result = docker::container_action(&socket, id, action).map_err(|e| format!("{e:#}"));
    app.state::<AppState>().request_refresh();
    result
}

/// Lists images, one row per tag, with the containers that use each.
/// Untagged rows last, otherwise by repository and tag.
pub fn list_images(app: &AppHandle) -> Result<Vec<ImageView>, String> {
    let socket = app.state::<AppState>().running_docker_socket()?;
    let images = docker::images(&socket).map_err(|e| format!("{e:#}"))?;
    // Usage is informational; don't fail the listing over it.
    let containers = docker::list(&socket, true).unwrap_or_default();

    let mut rows: Vec<ImageView> = images
        .iter()
        .flat_map(docker::Image::rows)
        .map(|r| ImageView {
            short_id: docker::short_image_id(&r.id),
            size_label: docker::format_bytes(r.size as f64),
            used_by: containers
                .iter()
                .filter(|c| c.image_id == r.id)
                .map(Container::name)
                .collect(),
            id: r.id,
            repository: r.repository,
            tag: r.tag,
            reference: r.reference,
            created: r.created,
            size: r.size,
        })
        .collect();
    rows.sort_by(|a, b| {
        let key = |r: &ImageView| (r.repository == "<none>", r.repository.clone(), r.tag.clone());
        key(a).cmp(&key(b))
    });
    Ok(rows)
}

/// Removes an image tag (or an untagged image by id). Returns a summary line.
pub fn remove_image(app: &AppHandle, reference: &str) -> Result<String, String> {
    let socket = app.state::<AppState>().running_docker_socket()?;
    docker::remove_image(&socket, reference)
        .map(|r| r.summary())
        .map_err(|e| format!("{e:#}"))
}

/// Lists volumes. `with_sizes` also asks the daemon to measure them, which
/// can take seconds, so the UI only does it on demand.
pub fn list_volumes(app: &AppHandle, with_sizes: bool) -> Result<Vec<VolumeView>, String> {
    let socket = app.state::<AppState>().running_docker_socket()?;
    let volumes = docker::volumes(&socket).map_err(|e| format!("{e:#}"))?;
    let containers = docker::list(&socket, true).unwrap_or_default();
    let sizes = if with_sizes {
        docker::volume_sizes(&socket).map_err(|e| format!("{e:#}"))?
    } else {
        HashMap::new()
    };

    let mut rows: Vec<VolumeView> = volumes
        .iter()
        .map(|v| {
            let size = sizes.get(&v.name).copied();
            VolumeView {
                name: v.name.clone(),
                driver: v.driver.clone(),
                mountpoint: v.mountpoint.clone(),
                created_at: v.created_at.clone(),
                anonymous: v.is_anonymous(),
                compose_project: v.compose_project().map(str::to_owned),
                size,
                size_label: size.map(|s| docker::format_bytes(s as f64)),
                used_by: containers
                    .iter()
                    .filter(|c| c.uses_volume(&v.name))
                    .map(Container::name)
                    .collect(),
            }
        })
        .collect();
    // Named before anonymous, then by name.
    rows.sort_by(|a, b| (a.anonymous, &a.name).cmp(&(b.anonymous, &b.name)));
    Ok(rows)
}

pub fn remove_volume(app: &AppHandle, name: &str) -> Result<(), String> {
    let socket = app.state::<AppState>().running_docker_socket()?;
    docker::remove_volume(&socket, name).map_err(|e| format!("{e:#}"))
}

/// Returns a summary line.
pub fn prune_volumes(app: &AppHandle, include_named: bool) -> Result<String, String> {
    let socket = app.state::<AppState>().running_docker_socket()?;
    docker::prune_volumes(&socket, include_named)
        .map(|r| r.volumes_summary())
        .map_err(|e| format!("{e:#}"))
}

/// Returns a summary line.
pub fn prune_images(app: &AppHandle, all: bool) -> Result<String, String> {
    let socket = app.state::<AppState>().running_docker_socket()?;
    docker::prune_images(&socket, all)
        .map(|r| r.images_summary())
        .map_err(|e| format!("{e:#}"))
}

// ------------------------------------------------------- container logs

/// Messages on a log stream's channel.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum LogEvent {
    Lines { lines: Vec<docker::LogLine> },
    /// The stream is over: the container stopped (`error: None`) or it failed.
    End { error: Option<String> },
}

/// Open log streams: session id → stop flag.
#[derive(Default)]
pub struct LogSessions {
    next: AtomicU64,
    open: Mutex<HashMap<u64, Arc<AtomicBool>>>,
}

/// Starts streaming a container's logs into `channel` on a background thread.
/// Returns the session id for [`stop_container_logs`].
pub fn start_container_logs(
    app: &AppHandle,
    id: String,
    tail: Option<u32>,
    channel: Channel<LogEvent>,
) -> Result<u64, String> {
    let socket = app.state::<AppState>().running_docker_socket()?;
    let sessions = app.state::<LogSessions>();
    let session = sessions.next.fetch_add(1, Ordering::Relaxed);
    let stop = Arc::new(AtomicBool::new(false));
    sessions.open.lock().unwrap_or_else(|e| e.into_inner()).insert(session, stop.clone());

    let handle = app.clone();
    std::thread::Builder::new()
        .name(format!("logs-{session}"))
        .spawn(move || {
            let result = docker::stream_logs(&socket, &id, tail, &stop, |lines| {
                // The page went away (reload, closed view): stop reading.
                if channel.send(LogEvent::Lines { lines }).is_err() {
                    stop.store(true, Ordering::Relaxed);
                }
            });
            if !stop.load(Ordering::Relaxed) {
                let _ = channel.send(LogEvent::End { error: result.err().map(|e| format!("{e:#}")) });
            }
            handle
                .state::<LogSessions>()
                .open
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&session);
        })
        .map_err(|e| e.to_string())?;
    Ok(session)
}

/// Stops a log stream; it ends within the socket poll interval (~200 ms).
pub fn stop_container_logs(app: &AppHandle, session: u64) {
    if let Some(stop) = app
        .state::<LogSessions>()
        .open
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&session)
    {
        stop.store(true, Ordering::Relaxed);
    }
}

pub fn save_config(app: &AppHandle, config: &VmConfig) -> Result<String, String> {
    let state = app.state::<AppState>();
    let profile = state
        .lock()
        .snapshot
        .selected
        .clone()
        .ok_or_else(|| "No Colima VM selected.".to_string())?;
    colima::write_config(&profile, config).map_err(|e| format!("{e:#}"))?;
    {
        let mut s = state.lock();
        if s.snapshot.selected.as_deref() == Some(profile.as_str()) {
            s.snapshot.config = Some(config.clone());
        }
    }
    state.request_refresh();
    Ok(colima::config_path(&profile).display().to_string())
}

/// Samples `/stats` for every running container while the stats view is open.
fn poll_stats(app: &AppHandle) {
    let state = app.state::<AppState>();
    let (generation, socket, ids) = {
        let s = state.lock();
        if !s.stats_active || s.busy.is_some() {
            return;
        }
        let Some(socket) = s.snapshot.socket.clone() else { return };
        let ids: Vec<String> = s
            .snapshot
            .containers
            .iter()
            .filter(|c| c.running)
            .map(|c| c.id.clone())
            .collect();
        (s.stats_generation, socket, ids)
    };

    // A container can vanish between list and stats; just skip it.
    let samples: Vec<_> = ids
        .into_iter()
        .filter_map(|id| docker::stats(&socket, &id).ok().map(|s| (id, s, Instant::now())))
        .collect();

    let views = {
        let mut s = state.lock();
        if s.stats_generation != generation || !s.stats_active {
            return;
        }
        let mut next_prev = HashMap::new();
        let mut views = HashMap::new();
        for (id, sample, at) in samples {
            let prev = s.stats_prev.get(&id);
            let elapsed = prev.map_or(0.0, |(_, t)| at.duration_since(*t).as_secs_f64());
            let computed = docker::compute_stats(prev.map(|(p, _)| p), &sample, elapsed);
            views.insert(id.clone(), StatsView::from(&computed));
            next_prev.insert(id, (sample, at));
        }
        // Replacing the map also drops containers that stopped.
        s.stats_prev = next_prev;
        views
    };
    let _ = app.emit("stats", views);
}
