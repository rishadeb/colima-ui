//! Minimal Docker Engine API client over the Colima unix socket.
//!
//! The handful of endpoints we need don't justify an HTTP stack, so we speak
//! HTTP/1.0 directly over a `UnixStream`. HTTP/1.0 makes
//! the daemon close the connection after the response (no keep-alive), so we
//! can simply read to EOF. Chunked bodies are still handled defensively.
//! The path is unversioned so the daemon picks its own default API version.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

const TIMEOUT: Duration = Duration::from_secs(5);
/// Covers Docker's default 10s stop grace period plus some slack.
const ACTION_TIMEOUT: Duration = Duration::from_secs(60);
/// Prunes and disk-usage scans walk the whole data directory.
const SLOW_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Container {
    pub id: String,
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub image: String,
    /// e.g. "running"
    #[serde(default)]
    pub state: String,
    /// e.g. "Up 5 minutes (healthy)"
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub ports: Vec<Port>,
    /// `sha256:…` of the image the container was created from.
    #[serde(rename = "ImageID", default)]
    pub image_id: String,
    #[serde(default)]
    pub mounts: Vec<ContainerMount>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ContainerMount {
    /// "volume", "bind", "tmpfs", …
    #[serde(rename = "Type", default)]
    pub kind: String,
    /// Volume name (empty for bind mounts).
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Port {
    pub private_port: u16,
    #[serde(default)]
    pub public_port: Option<u16>,
    #[serde(rename = "Type", default)]
    pub kind: String,
}

impl Container {
    pub fn uses_volume(&self, volume: &str) -> bool {
        self.mounts
            .iter()
            .any(|m| m.kind == "volume" && m.name.as_deref() == Some(volume))
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state.as_str(), "running" | "restarting" | "paused")
    }

    pub fn name(&self) -> String {
        self.names
            .first()
            .map(|n| n.trim_start_matches('/').to_string())
            .unwrap_or_else(|| self.short_id())
    }

    pub fn short_id(&self) -> String {
        self.id.chars().take(12).collect()
    }

    /// "8080→80/tcp, 5432/tcp" – deduplicated (IPv4 and IPv6 bindings repeat).
    pub fn ports_label(&self) -> String {
        let mut out: Vec<String> = Vec::new();
        for p in &self.ports {
            let s = match p.public_port {
                Some(public) => format!("{public}→{}/{}", p.private_port, p.kind),
                None => format!("{}/{}", p.private_port, p.kind),
            };
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out.join(", ")
    }
}

/// Resolve the Docker socket path from `colima status`'s `unix://…` URL,
/// falling back to the conventional location for the profile.
pub fn socket_path(status_socket: Option<&str>, profile_dir: &Path) -> PathBuf {
    status_socket
        .and_then(|s| s.strip_prefix("unix://"))
        .map(PathBuf::from)
        .unwrap_or_else(|| profile_dir.join("docker.sock"))
}

/// `GET /containers/json` – running only, or every container when `all`.
pub fn list(socket: &Path, all: bool) -> Result<Vec<Container>> {
    let path = if all { "/containers/json?all=true" } else { "/containers/json" };
    let body = request(socket, "GET", path)?;
    serde_json::from_slice(&body).context("unexpected /containers/json response")
}

// ----------------------------------------------------------------- images

/// One element of `GET /images/json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Image {
    /// `sha256:…`
    pub id: String,
    /// `null` (newer daemons) or `["<none>:<none>"]` (older ones) when untagged.
    #[serde(default)]
    pub repo_tags: Option<Vec<String>>,
    #[serde(default)]
    pub repo_digests: Option<Vec<String>>,
    /// Unix seconds.
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub size: i64,
}

/// One row of the images list: like `docker images`, one per tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRow {
    pub id: String,
    pub repository: String,
    pub tag: String,
    /// What to pass to `DELETE /images/{…}`: the `repo:tag`, or the id when untagged.
    pub reference: String,
    pub created: i64,
    pub size: u64,
}

impl Image {
    /// `docker images` rows: one per tag, or a single `<none>` row when untagged.
    pub fn rows(&self) -> Vec<ImageRow> {
        let row = |repository: &str, tag: &str, reference: &str| ImageRow {
            id: self.id.clone(),
            repository: repository.to_string(),
            tag: tag.to_string(),
            reference: reference.to_string(),
            created: self.created,
            size: self.size.max(0) as u64,
        };
        let tags: Vec<&String> = self
            .repo_tags
            .iter()
            .flatten()
            .filter(|t| t.as_str() != "<none>:<none>")
            .collect();
        if tags.is_empty() {
            // Pulled by digest only: show the repository the digest belongs to.
            let repo = self
                .repo_digests
                .iter()
                .flatten()
                .filter_map(|d| d.split_once('@').map(|(repo, _)| repo))
                .find(|r| *r != "<none>")
                .unwrap_or("<none>");
            return vec![row(repo, "<none>", &self.id)];
        }
        tags.into_iter()
            .map(|t| {
                let (repo, tag) = split_reference(t);
                row(repo, tag, t)
            })
            .collect()
    }
}

/// `"registry:5000/team/app:1.2"` → `("registry:5000/team/app", "1.2")`.
/// A colon before the last `/` belongs to a registry port, not a tag.
pub fn split_reference(reference: &str) -> (&str, &str) {
    match reference.rfind(':') {
        Some(i) if !reference[i..].contains('/') => (&reference[..i], &reference[i + 1..]),
        _ => (reference, "latest"),
    }
}

/// `sha256:49b5886…` → `49b588669d25`
pub fn short_image_id(id: &str) -> String {
    id.strip_prefix("sha256:").unwrap_or(id).chars().take(12).collect()
}

/// `GET /images/json` – top-level images (no intermediate layers).
pub fn images(socket: &Path) -> Result<Vec<Image>> {
    let body = request(socket, "GET", "/images/json")?;
    serde_json::from_slice(&body).context("unexpected /images/json response")
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DeleteEntry {
    #[serde(default)]
    untagged: Option<String>,
    #[serde(default)]
    deleted: Option<String>,
}

/// What `DELETE /images/{ref}` did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovedImage {
    pub untagged: Vec<String>,
    /// Image and layer ids that were deleted. Empty when only a tag was removed
    /// because the image still has other tags.
    pub deleted: usize,
}

impl RemovedImage {
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.untagged.is_empty() {
            parts.push(format!("untagged {}", self.untagged.join(", ")));
        }
        match self.deleted {
            0 => parts.push("image kept (still has other tags)".into()),
            1 => parts.push("deleted 1 image/layer".into()),
            n => parts.push(format!("deleted {n} images/layers")),
        }
        parts.join("; ")
    }
}

fn parse_removed(body: &[u8]) -> Result<RemovedImage> {
    let entries: Vec<DeleteEntry> =
        serde_json::from_slice(body).context("unexpected DELETE /images response")?;
    let mut out = RemovedImage::default();
    for e in entries {
        if let Some(t) = e.untagged {
            out.untagged.push(t);
        }
        if e.deleted.is_some() {
            out.deleted += 1;
        }
    }
    Ok(out)
}

/// `DELETE /images/{reference}` without `force`, like `docker rmi`: a tag is
/// untagged, and the image goes with its last tag. Images used by any
/// container (even a stopped one) are refused by Docker with a 409.
pub fn remove_image(socket: &Path, reference: &str) -> Result<RemovedImage> {
    let body = request(socket, "DELETE", &format!("/images/{reference}"))?;
    parse_removed(&body)
}

// ---------------------------------------------------------------- volumes

/// One element of `GET /volumes` (and of `/system/df`'s `Volumes`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Volume {
    pub name: String,
    #[serde(default)]
    pub driver: String,
    #[serde(default)]
    pub mountpoint: String,
    /// RFC 3339, e.g. "2026-11-02T09:14:05Z".
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub labels: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    pub usage_data: Option<VolumeUsage>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct VolumeUsage {
    /// Bytes; -1 when the daemon didn't compute it.
    #[serde(default)]
    pub size: i64,
}

impl Volume {
    fn label(&self, key: &str) -> Option<&str> {
        self.labels.as_ref()?.get(key).map(String::as_str)
    }

    /// Created by `docker run -v /path` or an image `VOLUME`, not by name.
    /// Docker 23+ labels these; older daemons give them a 64-hex-digit name.
    pub fn is_anonymous(&self) -> bool {
        self.label("com.docker.volume.anonymous").is_some()
            || (self.name.len() == 64 && self.name.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    pub fn compose_project(&self) -> Option<&str> {
        self.label("com.docker.compose.project")
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct VolumeList {
    #[serde(default)]
    volumes: Option<Vec<Volume>>,
}

/// `GET /volumes` – fast; no sizes.
pub fn volumes(socket: &Path) -> Result<Vec<Volume>> {
    let body = request(socket, "GET", "/volumes")?;
    parse_volumes(&body)
}

fn parse_volumes(body: &[u8]) -> Result<Vec<Volume>> {
    let list: VolumeList = serde_json::from_slice(body).context("unexpected /volumes response")?;
    Ok(list.volumes.unwrap_or_default())
}

/// Volume name → size in bytes, from `GET /system/df?type=volume`. The daemon
/// walks every volume to compute this, so it can take a while.
pub fn volume_sizes(socket: &Path) -> Result<std::collections::HashMap<String, u64>> {
    let body = request_with_timeout(socket, "GET", "/system/df?type=volume", SLOW_TIMEOUT)?;
    parse_volume_sizes(&body)
}

fn parse_volume_sizes(body: &[u8]) -> Result<std::collections::HashMap<String, u64>> {
    let df: VolumeList = serde_json::from_slice(body).context("unexpected /system/df response")?;
    Ok(df
        .volumes
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            let size = v.usage_data?.size;
            (size >= 0).then_some((v.name, size as u64))
        })
        .collect())
}

/// `DELETE /volumes/{name}` without `force`; Docker refuses (409) while any
/// container, even a stopped one, uses the volume.
pub fn remove_volume(socket: &Path, name: &str) -> Result<()> {
    request(socket, "DELETE", &format!("/volumes/{name}")).map(|_| ())
}

// ------------------------------------------------------------------ prune

/// What a prune removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Volumes removed, or image/layer ids deleted (Docker doesn't say which
    /// of those ids were images and which were layers).
    pub deleted: usize,
    /// Image tags removed (image prune only).
    pub untagged: usize,
    pub space_reclaimed: u64,
}

impl PruneReport {
    pub fn volumes_summary(&self) -> String {
        match self.deleted {
            0 => "nothing to prune: no unused volumes".into(),
            n => format!(
                "removed {n} volume{}, reclaimed {}",
                if n == 1 { "" } else { "s" },
                format_bytes(self.space_reclaimed as f64)
            ),
        }
    }

    pub fn images_summary(&self) -> String {
        if self.deleted == 0 && self.untagged == 0 {
            return "nothing to prune: no unused images".into();
        }
        let mut parts = Vec::new();
        if self.untagged > 0 {
            parts.push(format!("untagged {}", self.untagged));
        }
        parts.push(format!("deleted {} images/layers", self.deleted));
        parts.push(format!("reclaimed {}", format_bytes(self.space_reclaimed as f64)));
        parts.join(", ")
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawPrune {
    #[serde(default)]
    volumes_deleted: Option<Vec<String>>,
    #[serde(default)]
    images_deleted: Option<Vec<DeleteEntry>>,
    #[serde(default)]
    space_reclaimed: u64,
}

fn parse_prune(body: &[u8]) -> Result<PruneReport> {
    let raw: RawPrune = serde_json::from_slice(body).context("unexpected prune response")?;
    let images = raw.images_deleted.unwrap_or_default();
    Ok(PruneReport {
        deleted: raw.volumes_deleted.map_or(0, |v| v.len())
            + images.iter().filter(|e| e.deleted.is_some()).count(),
        untagged: images.iter().filter(|e| e.untagged.is_some()).count(),
        space_reclaimed: raw.space_reclaimed,
    })
}

/// Percent-encodes a query value (RFC 3986 unreserved characters pass through).
fn encode_query(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `POST /volumes/prune`. Since API 1.42 the daemon only prunes anonymous
/// volumes unless `all=true` is passed, matching `docker volume prune [-a]`.
pub fn prune_volumes(socket: &Path, include_named: bool) -> Result<PruneReport> {
    let path = if include_named {
        format!("/volumes/prune?filters={}", encode_query(r#"{"all":["true"]}"#))
    } else {
        "/volumes/prune".to_string()
    };
    parse_prune(&request_with_timeout(socket, "POST", &path, SLOW_TIMEOUT)?)
}

/// `POST /images/prune`: dangling images only, or every image no container
/// uses when `all` (like `docker image prune [-a]`).
pub fn prune_images(socket: &Path, all: bool) -> Result<PruneReport> {
    let path = if all {
        format!("/images/prune?filters={}", encode_query(r#"{"dangling":["false"]}"#))
    } else {
        "/images/prune".to_string()
    };
    parse_prune(&request_with_timeout(socket, "POST", &path, SLOW_TIMEOUT)?)
}

// ------------------------------------------------------------------- logs

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LogStream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    pub stream: LogStream,
    /// RFC 3339 with nanoseconds, as Docker sends it.
    pub timestamp: Option<String>,
    pub text: String,
}

/// Turns the raw `/containers/{id}/logs` byte stream into lines.
///
/// Non-TTY containers use Docker's multiplexed format: each message is a frame
/// with an 8-byte header `[stream, 0, 0, 0, size (u32 big-endian)]`. TTY
/// containers send raw bytes (all stdout). With `timestamps=1` every message
/// starts with `<RFC 3339> `. Data can arrive split at any byte, so partial
/// frames and lines are buffered until complete.
pub struct LogDecoder {
    tty: bool,
    /// Undecoded frame bytes (multiplexed mode).
    frames: Vec<u8>,
    /// Incomplete line per stream (index = `LogStream as usize`).
    partial: [Partial; 2],
}

#[derive(Default)]
struct Partial {
    /// Timestamp of the line's first message.
    ts: Option<String>,
    buf: Vec<u8>,
    /// Whether the line's timestamp has been dealt with. In TTY mode the
    /// prefix can be split across reads, so detection waits for enough bytes.
    ts_checked: bool,
}

impl Partial {
    /// TTY mode: strips a leading timestamp once it can be recognised, i.e.
    /// once a space arrived, the line ended (`force`), or it's clearly too long.
    fn resolve_ts(&mut self, force: bool) {
        if self.ts_checked || (!force && !self.buf.contains(&b' ') && self.buf.len() < 40) {
            return;
        }
        self.ts_checked = true;
        if let (Some(ts), rest) = split_timestamp(&self.buf) {
            self.buf = rest.to_vec();
            self.ts = Some(ts);
        }
    }
}

/// Longest line kept before it is cut, so a runaway line can't eat memory.
const MAX_LINE: usize = 64 * 1024;

impl LogDecoder {
    pub fn new(tty: bool) -> Self {
        Self { tty, frames: Vec::new(), partial: Default::default() }
    }

    pub fn push(&mut self, data: &[u8]) -> Vec<LogLine> {
        let mut out = Vec::new();
        if self.tty {
            self.feed(LogStream::Stdout, data, &mut out);
            return out;
        }
        self.frames.extend_from_slice(data);
        let mut at = 0;
        while self.frames.len() - at >= 8 {
            let header = &self.frames[at..at + 8];
            let size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
            if self.frames.len() - at - 8 < size {
                break;
            }
            // 0 = stdin (only echoed for attached TTYs), 1 = stdout, 2 = stderr.
            let stream = if header[0] == 2 { LogStream::Stderr } else { LogStream::Stdout };
            let payload = self.frames[at + 8..at + 8 + size].to_vec();
            // One frame = one log message, with its own timestamp prefix.
            let (ts, rest) = split_timestamp(&payload);
            let p = &mut self.partial[stream as usize];
            // Long lines arrive as several messages; keep the first timestamp.
            if p.buf.is_empty() && !p.ts_checked {
                p.ts = ts;
            }
            p.ts_checked = true;
            self.feed(stream, rest, &mut out);
            self.end_message(stream);
            at += 8 + size;
        }
        self.frames.drain(..at);
        out
    }

    /// Flushes unterminated lines at end of stream.
    pub fn finish(&mut self) -> Vec<LogLine> {
        let mut out = Vec::new();
        for stream in [LogStream::Stdout, LogStream::Stderr] {
            let p = &mut self.partial[stream as usize];
            if !p.buf.is_empty() || p.ts.is_some() {
                p.resolve_ts(true);
                out.push(line(stream, p.ts.take(), &p.buf));
            }
            *p = Partial::default();
        }
        out
    }

    /// Appends bytes and emits every completed line.
    fn feed(&mut self, stream: LogStream, mut data: &[u8], out: &mut Vec<LogLine>) {
        let tty = self.tty;
        let p = &mut self.partial[stream as usize];
        while !data.is_empty() {
            let nl = data.iter().position(|&b| b == b'\n');
            push_capped(&mut p.buf, &data[..nl.unwrap_or(data.len())]);
            if tty {
                p.resolve_ts(nl.is_some());
            }
            match nl {
                Some(nl) => {
                    out.push(line(stream, p.ts.take(), &p.buf));
                    p.buf.clear();
                    // Later lines of a multiplexed message carry no timestamp.
                    p.ts_checked = !tty;
                    data = &data[nl + 1..];
                }
                None => data = &[],
            }
        }
    }

    /// Call when the current multiplexed message is complete, so the next one
    /// may set a fresh timestamp. (Lines spanning messages keep the first.)
    fn end_message(&mut self, stream: LogStream) {
        let p = &mut self.partial[stream as usize];
        if p.buf.is_empty() {
            p.ts_checked = false;
        }
    }
}

fn push_capped(buf: &mut Vec<u8>, data: &[u8]) {
    let room = MAX_LINE.saturating_sub(buf.len());
    buf.extend_from_slice(&data[..data.len().min(room)]);
}

fn line(stream: LogStream, timestamp: Option<String>, bytes: &[u8]) -> LogLine {
    let text = String::from_utf8_lossy(bytes);
    LogLine { stream, timestamp, text: text.trim_end_matches('\r').to_string() }
}

/// `"2026-11-30T23:24:28.123456789Z hello"` → `(Some(ts), "hello")`.
fn split_timestamp(data: &[u8]) -> (Option<String>, &[u8]) {
    let Some(sp) = data.iter().position(|&b| b == b' ') else { return (None, data) };
    let head = &data[..sp];
    let looks_like_ts = head.len() >= 20
        && head[..4].iter().all(u8::is_ascii_digit)
        && head[4] == b'-'
        && head[10] == b'T'
        && (head.ends_with(b"Z") || head[19..].iter().any(|&b| b == b'+' || b == b'-'));
    if looks_like_ts {
        (Some(String::from_utf8_lossy(head).into_owned()), &data[sp + 1..])
    } else {
        (None, data)
    }
}

/// `GET /containers/{id}/json` → whether the container has a TTY, which
/// decides the log stream format.
pub fn container_tty(socket: &Path, id: &str) -> Result<bool> {
    let body = request(socket, "GET", &format!("/containers/{id}/json"))?;
    let v: serde_json::Value = serde_json::from_slice(&body).context("unexpected inspect response")?;
    Ok(v.pointer("/Config/Tty").and_then(serde_json::Value::as_bool).unwrap_or(false))
}

/// How often batches of lines are handed to `on_lines`.
const LOG_FLUSH: Duration = Duration::from_millis(100);
/// Socket read timeout, i.e. how quickly `stop` is noticed.
const LOG_POLL: Duration = Duration::from_millis(200);

/// Streams a container's logs until the container stops, an error occurs, or
/// `stop` is set. `tail` = lines of history first (`None` = all). Lines are
/// delivered in batches, at most every [`LOG_FLUSH`].
pub fn stream_logs(
    socket: &Path,
    id: &str,
    tail: Option<u32>,
    stop: &std::sync::atomic::AtomicBool,
    mut on_lines: impl FnMut(Vec<LogLine>),
) -> Result<()> {
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    let tty = container_tty(socket, id)?;
    let tail = tail.map_or_else(|| "all".to_string(), |n| n.to_string());
    let path = format!("/containers/{id}/logs?follow=1&stdout=1&stderr=1&timestamps=1&tail={tail}");

    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("cannot connect to Docker at {}", socket.display()))?;
    stream.set_read_timeout(Some(LOG_POLL))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    write!(stream, "GET {path} HTTP/1.0\r\nHost: docker\r\n\r\n")?;

    let mut decoder = LogDecoder::new(tty);
    let mut head: Option<Vec<u8>> = Some(Vec::new()); // until the headers are parsed
    let mut pending = Vec::new();
    let mut last_flush = Instant::now();
    let started = Instant::now();
    let mut buf = vec![0u8; 64 * 1024];

    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let n = match stream.read(&mut buf) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                if head.is_some() && started.elapsed() > TIMEOUT {
                    bail!("Docker did not answer the logs request");
                }
                if !pending.is_empty() && last_flush.elapsed() >= LOG_FLUSH {
                    on_lines(std::mem::take(&mut pending));
                    last_flush = Instant::now();
                }
                continue;
            }
            Err(e) => return Err(e).context("reading container logs"),
        };

        if n == 0 {
            // EOF: the container stopped (or wasn't running to begin with).
            if let Some(h) = head {
                // Connection closed before/with the headers: let the normal
                // response parser produce the error.
                parse_response("GET", &path, &h)?;
            }
            pending.extend(decoder.finish());
            if !pending.is_empty() {
                on_lines(pending);
            }
            return Ok(());
        }

        let mut data = &buf[..n];
        if let Some(h) = head.as_mut() {
            h.extend_from_slice(data);
            let Some(split) = h.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
            let header_text = String::from_utf8_lossy(&h[..split]).to_ascii_lowercase();
            let code: u16 = header_text
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|c| c.parse().ok())
                .unwrap_or(0);
            if !(200..300).contains(&code) {
                // Error bodies are small; read the rest and report Docker's message.
                stream.set_read_timeout(Some(TIMEOUT))?;
                let mut rest = h.clone();
                let _ = stream.read_to_end(&mut rest);
                parse_response("GET", &path, &rest)?;
                bail!("Docker answered {code} to the logs request");
            }
            if header_text.lines().any(|l| l.starts_with("transfer-encoding:") && l.contains("chunked")) {
                bail!("unexpected chunked logs stream from Docker");
            }
            let body = h[split + 4..].to_vec();
            head = None;
            pending.extend(decoder.push(&body));
            data = &[];
        }
        if !data.is_empty() {
            pending.extend(decoder.push(data));
        }
        if !pending.is_empty() && (last_flush.elapsed() >= LOG_FLUSH || pending.len() >= 2000) {
            on_lines(std::mem::take(&mut pending));
            last_flush = Instant::now();
        }
    }
}

// ------------------------------------------------------------------ stats

/// Subset of `GET /containers/{id}/stats` we care about.
#[derive(Debug, Clone, Default, Deserialize)]
struct RawStats {
    #[serde(default)]
    cpu_stats: RawCpu,
    #[serde(default)]
    memory_stats: RawMemory,
    #[serde(default)]
    blkio_stats: RawBlkio,
    #[serde(default)]
    networks: Option<std::collections::HashMap<String, RawNet>>,
    #[serde(default)]
    pids_stats: RawPids,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawCpu {
    #[serde(default)]
    cpu_usage: RawCpuUsage,
    #[serde(default)]
    system_cpu_usage: u64,
    #[serde(default)]
    online_cpus: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawCpuUsage {
    #[serde(default)]
    total_usage: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawMemory {
    #[serde(default)]
    usage: u64,
    #[serde(default)]
    limit: u64,
    #[serde(default)]
    /// Kernel-specific keys; values are read leniently so one odd entry can't
    /// fail the whole response.
    stats: std::collections::HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawBlkio {
    #[serde(default)]
    io_service_bytes_recursive: Option<Vec<RawBlkioEntry>>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawBlkioEntry {
    #[serde(default)]
    op: String,
    #[serde(default)]
    value: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawNet {
    #[serde(default)]
    rx_bytes: u64,
    #[serde(default)]
    tx_bytes: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawPids {
    #[serde(default)]
    current: u64,
}

/// One point-in-time reading of a container's cumulative counters.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StatsSample {
    pub cpu_total: u64,
    pub system_cpu: u64,
    pub online_cpus: u32,
    pub mem_used: u64,
    pub mem_limit: u64,
    pub blk_read: u64,
    pub blk_write: u64,
    pub net_rx: u64,
    pub net_tx: u64,
    pub pids: u64,
}

impl StatsSample {
    fn from_raw(r: RawStats) -> Self {
        // Same as the docker CLI: page cache that can be reclaimed isn't "used".
        // cgroup v2 reports `inactive_file`, cgroup v1 `total_inactive_file`.
        let cache = r
            .memory_stats
            .stats
            .get("inactive_file")
            .or_else(|| r.memory_stats.stats.get("total_inactive_file"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let (mut blk_read, mut blk_write) = (0, 0);
        for e in r.blkio_stats.io_service_bytes_recursive.unwrap_or_default() {
            match e.op.to_ascii_lowercase().as_str() {
                "read" => blk_read += e.value,
                "write" => blk_write += e.value,
                _ => {}
            }
        }
        let (net_rx, net_tx) = r
            .networks
            .unwrap_or_default()
            .values()
            .fold((0, 0), |(rx, tx), n| (rx + n.rx_bytes, tx + n.tx_bytes));
        Self {
            cpu_total: r.cpu_stats.cpu_usage.total_usage,
            system_cpu: r.cpu_stats.system_cpu_usage,
            online_cpus: r.cpu_stats.online_cpus.max(1),
            mem_used: r.memory_stats.usage.saturating_sub(cache),
            mem_limit: r.memory_stats.limit,
            blk_read,
            blk_write,
            net_rx,
            net_tx,
            pids: r.pids_stats.current,
        }
    }
}

/// Values ready for display. Rates and CPU need two samples, so they are
/// `None` right after the first poll (or after a counter reset on restart).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ContainerStats {
    /// docker-CLI style: 100% = one full core, so the max is `online_cpus × 100`.
    pub cpu_percent: Option<f64>,
    pub online_cpus: u32,
    pub mem_used: u64,
    pub mem_limit: u64,
    /// Bytes per second.
    pub blk_read_rate: Option<f64>,
    pub blk_write_rate: Option<f64>,
    pub net_rx_rate: Option<f64>,
    pub net_tx_rate: Option<f64>,
    pub pids: u64,
}

impl ContainerStats {
    /// CPU as a fraction of the whole VM (0.0–1.0), for the bar.
    pub fn cpu_fraction(&self) -> f32 {
        self.cpu_percent
            .map_or(0.0, |p| (p / (self.online_cpus.max(1) as f64 * 100.0)) as f32)
            .clamp(0.0, 1.0)
    }

    pub fn mem_fraction(&self) -> f32 {
        if self.mem_limit == 0 {
            return 0.0;
        }
        (self.mem_used as f64 / self.mem_limit as f64).clamp(0.0, 1.0) as f32
    }

    pub fn blk_rate(&self) -> Option<f64> {
        Some(self.blk_read_rate? + self.blk_write_rate?)
    }

    pub fn net_rate(&self) -> Option<f64> {
        Some(self.net_rx_rate? + self.net_tx_rate?)
    }
}

/// Derives display values from the current sample and, if available, the
/// previous one taken `elapsed_secs` earlier.
pub fn compute_stats(prev: Option<&StatsSample>, cur: &StatsSample, elapsed_secs: f64) -> ContainerStats {
    let rate = |now: u64, before: u64| -> Option<f64> {
        // A counter going backwards means the container restarted.
        (elapsed_secs > 0.0 && now >= before).then(|| (now - before) as f64 / elapsed_secs)
    };
    let p = prev.filter(|_| elapsed_secs > 0.0);

    let cpu_percent = p.and_then(|p| {
        let cpu_delta = cur.cpu_total.checked_sub(p.cpu_total)?;
        let sys_delta = cur.system_cpu.checked_sub(p.system_cpu)?;
        (sys_delta > 0)
            .then(|| cpu_delta as f64 / sys_delta as f64 * cur.online_cpus as f64 * 100.0)
    });

    ContainerStats {
        cpu_percent,
        online_cpus: cur.online_cpus,
        mem_used: cur.mem_used,
        mem_limit: cur.mem_limit,
        blk_read_rate: p.and_then(|p| rate(cur.blk_read, p.blk_read)),
        blk_write_rate: p.and_then(|p| rate(cur.blk_write, p.blk_write)),
        net_rx_rate: p.and_then(|p| rate(cur.net_rx, p.net_rx)),
        net_tx_rate: p.and_then(|p| rate(cur.net_tx, p.net_tx)),
        pids: cur.pids,
    }
}

fn parse_stats(body: &[u8]) -> Result<StatsSample> {
    let raw: RawStats = serde_json::from_slice(body).context("unexpected stats response")?;
    Ok(StatsSample::from_raw(raw))
}

/// `GET /containers/{id}/stats?stream=false&one-shot=true` – returns
/// immediately (no 1s wait for `precpu_stats`); deltas are computed by the caller.
pub fn stats(socket: &Path, id: &str) -> Result<StatsSample> {
    let body = request(socket, "GET", &format!("/containers/{id}/stats?stream=false&one-shot=true"))?;
    parse_stats(&body)
}

/// 1536 → "1.5 KiB"
pub fn format_bytes(bytes: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes.max(0.0);
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{v:.0} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", UNITS[unit])
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

pub fn format_rate(bytes_per_sec: Option<f64>) -> String {
    bytes_per_sec.map_or_else(|| "—".into(), |r| format!("{}/s", format_bytes(r)))
}

// -------------------------------------------------------------- lifecycle

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ContainerAction {
    Start,
    Stop,
    Restart,
    Remove,
}

/// Performs a lifecycle action on a container.
///
/// * start   → `POST /containers/{id}/start`
/// * stop    → `POST /containers/{id}/stop`
/// * restart → `POST /containers/{id}/restart`
/// * remove  → `DELETE /containers/{id}?force=true` (force: also kills a running container;
///   anonymous volumes are kept, matching `docker rm -f` without `-v`)
///
/// Stop and restart block until the container's own stop timeout (default 10s)
/// elapses, so they use a longer socket timeout than reads.
pub fn container_action(socket: &Path, id: &str, action: ContainerAction) -> Result<()> {
    let (method, path) = match action {
        ContainerAction::Start => ("POST", format!("/containers/{id}/start")),
        ContainerAction::Stop => ("POST", format!("/containers/{id}/stop")),
        ContainerAction::Restart => ("POST", format!("/containers/{id}/restart")),
        ContainerAction::Remove => ("DELETE", format!("/containers/{id}?force=true")),
    };
    request(socket, method, &path).map(|_| ())
}

fn request(socket: &Path, method: &str, path: &str) -> Result<Vec<u8>> {
    let timeout = if method == "GET" { TIMEOUT } else { ACTION_TIMEOUT };
    request_with_timeout(socket, method, path, timeout)
}

fn request_with_timeout(socket: &Path, method: &str, path: &str, timeout: Duration) -> Result<Vec<u8>> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("cannot connect to Docker at {}", socket.display()))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    write!(
        stream,
        "{method} {path} HTTP/1.0\r\nHost: docker\r\nAccept: application/json\r\nContent-Length: 0\r\n\r\n"
    )?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    parse_response(method, path, &raw)
}

/// Splits a raw HTTP response into status and body, turning non-success
/// statuses into errors carrying Docker's `message`.
fn parse_response(method: &str, path: &str, raw: &[u8]) -> Result<Vec<u8>> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response from Docker"))?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let body = &raw[split + 4..];

    let status_line = head.lines().next().unwrap_or_default();
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    // 2xx = success; 304 = "already started/stopped", which is fine for us.
    if !(200..300).contains(&code) && code != 304 {
        // Docker error bodies are `{"message": "..."}`.
        let message = serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v.get("message")?.as_str().map(str::to_owned))
            .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_string());
        bail!("Docker: {message} ({method} {path} → {code})");
    }

    let chunked = head.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    Ok(if chunked { dechunk(body)? } else { body.to_vec() })
}

fn dechunk(mut body: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = body
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| anyhow!("bad chunk header"))?;
        let size_str = String::from_utf8_lossy(&body[..line_end]);
        let size = usize::from_str_radix(size_str.split(';').next().unwrap_or("").trim(), 16)?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if body.len() < size {
            bail!("truncated chunk");
        }
        out.extend_from_slice(&body[..size]);
        body = body.get(size + 2..).unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(json: &str) -> Container {
        serde_json::from_str(json).unwrap()
    }

    fn port(private: u16, public: Option<u16>, kind: &str) -> Port {
        Port { private_port: private, public_port: public, kind: kind.into() }
    }

    fn with_ports(ports: Vec<Port>) -> Container {
        let mut c = container(r#"{"Id":"abc"}"#);
        c.ports = ports;
        c
    }

    // ---------------------------------------------------------- deserialise

    #[test]
    fn deserialises_engine_api_payload() {
        // Shape of a real `GET /containers/json` element (extra fields ignored).
        let c = container(
            r#"{
                "Id": "49b588669d2574d20e9cdd97841144e7c3e48faecbe4e91fdd7b4352ee1b2029",
                "Names": ["/web"],
                "Image": "nginx:alpine",
                "ImageID": "sha256:deadbeef",
                "Command": "nginx -g 'daemon off;'",
                "Created": 1764540000,
                "State": "running",
                "Status": "Up 5 minutes (healthy)",
                "Ports": [
                    {"IP": "0.0.0.0", "PrivatePort": 80, "PublicPort": 8080, "Type": "tcp"},
                    {"IP": "::", "PrivatePort": 80, "PublicPort": 8080, "Type": "tcp"}
                ],
                "Labels": {"com.docker.compose.project": "demo"},
                "HostConfig": {"NetworkMode": "bridge"}
            }"#,
        );
        assert_eq!(c.name(), "web");
        assert_eq!(c.image, "nginx:alpine");
        assert_eq!(c.state, "running");
        assert_eq!(c.status, "Up 5 minutes (healthy)");
        assert_eq!(c.ports.len(), 2);
        assert_eq!(c.short_id(), "49b588669d25");
    }

    #[test]
    fn deserialises_minimal_payload_with_defaults() {
        let c = container(r#"{"Id":"abc"}"#);
        assert!(c.names.is_empty() && c.ports.is_empty());
        assert_eq!(c.state, "");
    }

    #[test]
    fn deserialises_list_response() {
        let list: Vec<Container> =
            serde_json::from_str(r#"[{"Id":"a","Names":["/x"]},{"Id":"b","Names":["/y"]}]"#)
                .unwrap();
        assert_eq!(list.iter().map(Container::name).collect::<Vec<_>>(), ["x", "y"]);
    }

    // ------------------------------------------------------------- helpers

    #[test]
    fn name_strips_leading_slash() {
        assert_eq!(container(r#"{"Id":"abc","Names":["/db"]}"#).name(), "db");
    }

    #[test]
    fn name_uses_first_of_several() {
        assert_eq!(
            container(r#"{"Id":"abc","Names":["/app","/legacy/alias"]}"#).name(),
            "app"
        );
    }

    #[test]
    fn name_falls_back_to_short_id() {
        let c = container(r#"{"Id":"0123456789abcdef0123","Names":[]}"#);
        assert_eq!(c.name(), "0123456789ab");
    }

    #[test]
    fn short_id_handles_short_ids() {
        assert_eq!(container(r#"{"Id":"abc"}"#).short_id(), "abc");
    }

    #[test]
    fn is_running_by_state() {
        for (state, expected) in [
            ("running", true),
            ("restarting", true),
            ("paused", true),
            ("exited", false),
            ("created", false),
            ("dead", false),
            ("removing", false),
            ("", false),
        ] {
            let c = container(&format!(r#"{{"Id":"a","State":"{state}"}}"#));
            assert_eq!(c.is_running(), expected, "state {state:?}");
        }
    }

    #[test]
    fn ports_label_dedupes_ipv4_and_ipv6_bindings() {
        let c = with_ports(vec![port(80, Some(8080), "tcp"), port(80, Some(8080), "tcp")]);
        assert_eq!(c.ports_label(), "8080→80/tcp");
    }

    #[test]
    fn ports_label_shows_unpublished_and_mixed_protocols() {
        let c = with_ports(vec![
            port(5432, None, "tcp"),
            port(53, Some(5353), "udp"),
            port(53, Some(5353), "tcp"),
        ]);
        assert_eq!(c.ports_label(), "5432/tcp, 5353→53/udp, 5353→53/tcp");
    }

    #[test]
    fn ports_label_empty_when_no_ports() {
        assert_eq!(with_ports(vec![]).ports_label(), "");
    }

    #[test]
    fn socket_path_from_status_url() {
        let p = socket_path(
            Some("unix:///Users/me/.colima/work/docker.sock"),
            Path::new("/ignored"),
        );
        assert_eq!(p, PathBuf::from("/Users/me/.colima/work/docker.sock"));
    }

    #[test]
    fn socket_path_falls_back_to_profile_dir() {
        let dir = Path::new("/Users/me/.colima/default");
        assert_eq!(socket_path(None, dir), dir.join("docker.sock"));
        // Non-unix URLs can't be dialled by this client; use the default socket.
        assert_eq!(socket_path(Some("tcp://127.0.0.1:2375"), dir), dir.join("docker.sock"));
    }

    // ------------------------------------------------------- http responses

    fn http(status: &str, headers: &str, body: &str) -> Vec<u8> {
        format!("HTTP/1.0 {status}\r\nContent-Type: application/json\r\n{headers}\r\n{body}")
            .into_bytes()
    }

    #[test]
    fn response_200_returns_body() {
        let body = parse_response("GET", "/containers/json", &http("200 OK", "", "[]")).unwrap();
        assert_eq!(body, b"[]");
    }

    #[test]
    fn response_204_and_304_are_success() {
        for status in ["204 No Content", "304 Not Modified"] {
            let body = parse_response("POST", "/containers/x/stop", &http(status, "", "")).unwrap();
            assert!(body.is_empty(), "{status}");
        }
    }

    #[test]
    fn response_error_surfaces_docker_message() {
        let raw = http("404 Not Found", "", r#"{"message":"No such container: x"}"#);
        let err = parse_response("DELETE", "/containers/x?force=true", &raw).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Docker: No such container: x (DELETE /containers/x?force=true → 404)"
        );
    }

    #[test]
    fn response_error_with_non_json_body_uses_raw_text() {
        let raw = http("500 Internal Server Error", "", "  boom  ");
        let err = parse_response("POST", "/p", &raw).unwrap_err().to_string();
        assert!(err.contains("boom") && err.contains("500"), "{err}");
    }

    #[test]
    fn response_with_chunked_body_is_decoded() {
        let raw = http("200 OK", "Transfer-Encoding: chunked\r\n", "2\r\n[]\r\n0\r\n\r\n");
        assert_eq!(parse_response("GET", "/p", &raw).unwrap(), b"[]");
    }

    #[test]
    fn response_without_header_terminator_is_an_error() {
        assert!(parse_response("GET", "/p", b"HTTP/1.0 200 OK\r\n").is_err());
        assert!(parse_response("GET", "/p", b"").is_err());
    }

    #[test]
    fn response_with_garbage_status_line_is_an_error() {
        assert!(parse_response("GET", "/p", b"nonsense\r\n\r\n[]").is_err());
    }

    #[test]
    fn dechunk_rejects_truncated_input() {
        assert!(dechunk(b"a\r\nshort").is_err());
        assert!(dechunk(b"zz\r\n").is_err());
        assert!(dechunk(b"").is_err());
    }

    // --------------------------------------------------------------- stats

    /// Trimmed real one-shot response from Docker 29 on Colima (cgroup v2).
    const STATS_V2: &str = r#"{
        "id": "13aa3cb8", "name": "/new-db-1",
        "cpu_stats": {"cpu_usage": {"total_usage": 143160000}, "system_cpu_usage": 6246020000000, "online_cpus": 4},
        "precpu_stats": {"cpu_usage": {"total_usage": 0}},
        "memory_stats": {"usage": 59838464, "limit": 4095205376,
                         "stats": {"inactive_file": 3710976, "anon": 7557120, "file": 49246208}},
        "networks": {"eth0": {"rx_bytes": 1016, "tx_bytes": 126}},
        "pids_stats": {"current": 8, "limit": 18446744073709551615},
        "blkio_stats": {"io_service_bytes_recursive": [
            {"major": 253, "minor": 16, "op": "read", "value": 0},
            {"major": 253, "minor": 16, "op": "write", "value": 12288}
        ], "io_serviced_recursive": null}
    }"#;

    fn sample(cpu: u64, sys: u64, io: u64) -> StatsSample {
        StatsSample {
            cpu_total: cpu,
            system_cpu: sys,
            online_cpus: 4,
            mem_used: 512,
            mem_limit: 1024,
            blk_read: io,
            blk_write: io * 2,
            net_rx: io * 3,
            net_tx: io * 4,
            pids: 1,
        }
    }

    #[test]
    fn parses_cgroup_v2_stats() {
        let s = parse_stats(STATS_V2.as_bytes()).unwrap();
        assert_eq!(s.cpu_total, 143_160_000);
        assert_eq!(s.system_cpu, 6_246_020_000_000);
        assert_eq!(s.online_cpus, 4);
        assert_eq!(s.mem_used, 59_838_464 - 3_710_976, "page cache excluded");
        assert_eq!(s.mem_limit, 4_095_205_376);
        assert_eq!((s.blk_read, s.blk_write), (0, 12_288));
        assert_eq!((s.net_rx, s.net_tx), (1016, 126));
        assert_eq!(s.pids, 8);
    }

    #[test]
    fn parses_cgroup_v1_cache_key_and_uppercase_ops() {
        let s = parse_stats(
            br#"{"memory_stats": {"usage": 1000, "limit": 4000, "stats": {"total_inactive_file": 400}},
                 "blkio_stats": {"io_service_bytes_recursive": [
                    {"op": "Read", "value": 10}, {"op": "Write", "value": 20},
                    {"op": "Read", "value": 5}, {"op": "Total", "value": 35}]}}"#,
        )
        .unwrap();
        assert_eq!(s.mem_used, 600);
        assert_eq!((s.blk_read, s.blk_write), (15, 20), "summed across devices, Total ignored");
    }

    #[test]
    fn parses_sparse_stats_without_failing() {
        // Stopped/odd containers return nulls and missing sections.
        let s = parse_stats(
            br#"{"networks": null, "blkio_stats": {"io_service_bytes_recursive": null},
                 "memory_stats": {"stats": {"weird": -1, "inactive_file": "nan"}}}"#,
        )
        .unwrap();
        assert_eq!(s, StatsSample { online_cpus: 1, ..Default::default() });
    }

    #[test]
    fn sums_multiple_networks() {
        let s = parse_stats(
            br#"{"networks": {"eth0": {"rx_bytes": 10, "tx_bytes": 1}, "eth1": {"rx_bytes": 5, "tx_bytes": 2}}}"#,
        )
        .unwrap();
        assert_eq!((s.net_rx, s.net_tx), (15, 3));
    }

    #[test]
    fn cpu_percent_matches_docker_cli_formula() {
        // 0.5 s of container CPU over 4 s of system CPU on 4 cores = 50% (half a core).
        let prev = sample(1_000_000_000, 100_000_000_000, 0);
        let cur = sample(1_500_000_000, 104_000_000_000, 0);
        let s = compute_stats(Some(&prev), &cur, 1.0);
        assert!((s.cpu_percent.unwrap() - 50.0).abs() < 1e-9);
        assert!((s.cpu_fraction() - 0.125).abs() < 1e-6, "50% of 400%");
    }

    #[test]
    fn rates_are_bytes_per_second() {
        let s = compute_stats(Some(&sample(0, 0, 1000)), &sample(0, 0, 3000), 2.0);
        assert_eq!(s.blk_read_rate, Some(1000.0));
        assert_eq!(s.blk_write_rate, Some(2000.0));
        assert_eq!(s.net_rx_rate, Some(3000.0));
        assert_eq!(s.net_tx_rate, Some(4000.0));
        assert_eq!(s.blk_rate(), Some(3000.0));
        assert_eq!(s.net_rate(), Some(7000.0));
    }

    #[test]
    fn first_sample_has_memory_but_no_rates() {
        let s = compute_stats(None, &sample(5, 5, 5), 0.0);
        assert_eq!(s.cpu_percent, None);
        assert_eq!(s.blk_rate(), None);
        assert_eq!(s.net_rate(), None);
        assert_eq!((s.mem_used, s.mem_limit), (512, 1024));
        assert_eq!(s.mem_fraction(), 0.5);
        assert_eq!(s.cpu_fraction(), 0.0);
    }

    #[test]
    fn counter_reset_after_restart_yields_no_rate() {
        let s = compute_stats(Some(&sample(9_000, 9_000, 9_000)), &sample(10, 20_000, 10), 2.0);
        assert_eq!(s.cpu_percent, None);
        assert_eq!(s.blk_read_rate, None);
        assert_eq!(s.net_tx_rate, None);
    }

    #[test]
    fn zero_elapsed_or_zero_system_delta_is_safe() {
        let a = sample(1, 1, 1);
        assert_eq!(compute_stats(Some(&a), &a, 0.0).cpu_percent, None);
        assert_eq!(compute_stats(Some(&a), &a, 1.0).cpu_percent, None, "no system delta");
        assert_eq!(compute_stats(Some(&a), &a, 1.0).blk_rate(), Some(0.0));
    }

    #[test]
    fn fractions_are_clamped() {
        let s = ContainerStats {
            cpu_percent: Some(900.0),
            online_cpus: 4,
            mem_used: 10,
            mem_limit: 0,
            ..Default::default()
        };
        assert_eq!(s.cpu_fraction(), 1.0);
        assert_eq!(s.mem_fraction(), 0.0, "unknown limit");
    }

    #[test]
    fn formats_bytes_and_rates() {
        assert_eq!(format_bytes(0.0), "0 B");
        assert_eq!(format_bytes(1023.0), "1023 B");
        assert_eq!(format_bytes(1536.0), "1.5 KiB");
        assert_eq!(format_bytes(56_127_488.0), "53.5 MiB");
        assert_eq!(format_bytes(4_095_205_376.0), "3.8 GiB");
        assert_eq!(format_bytes(200.0 * 1024.0 * 1024.0), "200 MiB");
        assert_eq!(format_bytes(-5.0), "0 B");
        assert_eq!(format_rate(Some(2048.0)), "2.0 KiB/s");
        assert_eq!(format_rate(None), "—");
    }

    // -------------------------------------------------------------- images

    fn image(json: &str) -> Image {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn image_rows_one_per_tag() {
        let img = image(
            r#"{"Id":"sha256:abc","RepoTags":["nginx:alpine","nginx:1.27-alpine"],
                "RepoDigests":["nginx@sha256:d1"],"Created":1700000000,"Size":52000000,
                "SharedSize":-1,"Containers":-1}"#,
        );
        let rows = img.rows();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].repository.as_str(), rows[0].tag.as_str()), ("nginx", "alpine"));
        assert_eq!(rows[0].reference, "nginx:alpine");
        assert_eq!(rows[1].tag, "1.27-alpine");
        assert_eq!((rows[1].created, rows[1].size), (1_700_000_000, 52_000_000));
    }

    #[test]
    fn untagged_images_get_one_none_row_deleted_by_id() {
        for tags in [r#"null"#, r#"[]"#, r#"["<none>:<none>"]"#] {
            let img = image(&format!(r#"{{"Id":"sha256:dead","RepoTags":{tags}}}"#));
            assert_eq!(
                img.rows(),
                vec![ImageRow {
                    id: "sha256:dead".into(),
                    repository: "<none>".into(),
                    tag: "<none>".into(),
                    reference: "sha256:dead".into(),
                    created: 0,
                    size: 0,
                }],
                "RepoTags: {tags}"
            );
        }
    }

    #[test]
    fn digest_only_image_shows_its_repository() {
        let img = image(r#"{"Id":"sha256:x","RepoTags":[],"RepoDigests":["redis@sha256:abc"]}"#);
        let rows = img.rows();
        assert_eq!((rows[0].repository.as_str(), rows[0].tag.as_str()), ("redis", "<none>"));
        assert_eq!(rows[0].reference, "sha256:x");
    }

    #[test]
    fn splits_references_with_registry_ports() {
        assert_eq!(split_reference("nginx:alpine"), ("nginx", "alpine"));
        assert_eq!(split_reference("registry.local:5000/team/app:1.2"), ("registry.local:5000/team/app", "1.2"));
        assert_eq!(split_reference("registry.local:5000/team/app"), ("registry.local:5000/team/app", "latest"));
        assert_eq!(split_reference("ghcr.io/org/tool"), ("ghcr.io/org/tool", "latest"));
    }

    #[test]
    fn short_image_id_strips_algorithm() {
        assert_eq!(short_image_id("sha256:49b588669d2574d20e9cdd97"), "49b588669d25");
        assert_eq!(short_image_id("abc"), "abc");
    }

    #[test]
    fn container_image_id_is_read() {
        let c = container(r#"{"Id":"a","ImageID":"sha256:img"}"#);
        assert_eq!(c.image_id, "sha256:img");
    }

    #[test]
    fn parses_delete_response() {
        let r = parse_removed(
            br#"[{"Untagged":"nginx:alpine"},{"Untagged":"nginx@sha256:d1"},
                 {"Deleted":"sha256:abc"},{"Deleted":"sha256:layer1"}]"#,
        )
        .unwrap();
        assert_eq!(r.untagged, ["nginx:alpine", "nginx@sha256:d1"]);
        assert_eq!(r.deleted, 2);
        assert_eq!(r.summary(), "untagged nginx:alpine, nginx@sha256:d1; deleted 2 images/layers");

        let only_tag = parse_removed(br#"[{"Untagged":"nginx:old"}]"#).unwrap();
        assert_eq!(only_tag.summary(), "untagged nginx:old; image kept (still has other tags)");
    }

    #[test]
    fn delete_conflict_surfaces_docker_message() {
        let raw = http(
            "409 Conflict",
            "",
            r#"{"message":"conflict: unable to delete abc (must be forced) - image is being used by stopped container def"}"#,
        );
        let err = parse_response("DELETE", "/images/nginx:alpine", &raw).unwrap_err().to_string();
        assert!(err.contains("being used by stopped container") && err.contains("409"), "{err}");
    }

    // ------------------------------------------------------------- volumes

    #[test]
    fn parses_volume_list() {
        let v = parse_volumes(
            br#"{"Volumes":[
                {"Name":"pgdata","Driver":"local","Mountpoint":"/var/lib/docker/volumes/pgdata/_data",
                 "CreatedAt":"2026-11-02T09:14:05Z","Labels":{"com.docker.compose.project":"shop"},
                 "Scope":"local","Options":null,"UsageData":null},
                {"Name":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","Driver":"local","Labels":null},
                {"Name":"tmpcache","Labels":{"com.docker.volume.anonymous":""}}
            ],"Warnings":null}"#,
        )
        .unwrap();
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].name, "pgdata");
        assert_eq!(v[0].created_at, "2026-11-02T09:14:05Z");
        assert_eq!(v[0].compose_project(), Some("shop"));
        assert!(!v[0].is_anonymous());
        assert!(v[1].is_anonymous(), "64-hex name on older daemons");
        assert!(v[2].is_anonymous(), "label on Docker 23+");
        assert_eq!(v[1].compose_project(), None);
    }

    #[test]
    fn empty_volume_list_may_be_null() {
        assert!(parse_volumes(br#"{"Volumes":null,"Warnings":null}"#).unwrap().is_empty());
        assert!(parse_volumes(br#"{}"#).unwrap().is_empty());
    }

    #[test]
    fn parses_volume_sizes_from_system_df() {
        let sizes = parse_volume_sizes(
            br#"{"Volumes":[
                {"Name":"a","UsageData":{"Size":4096,"RefCount":1}},
                {"Name":"b","UsageData":{"Size":-1,"RefCount":-1}},
                {"Name":"c"}
            ],"Images":null}"#,
        )
        .unwrap();
        assert_eq!(sizes.get("a"), Some(&4096));
        assert!(!sizes.contains_key("b"), "-1 means not computed");
        assert!(!sizes.contains_key("c"));
    }

    #[test]
    fn container_volume_usage() {
        let c = container(
            r#"{"Id":"a","Mounts":[
                {"Type":"bind","Source":"/Users/me","Destination":"/src"},
                {"Type":"volume","Name":"pgdata","Destination":"/var/lib/postgresql"}
            ]}"#,
        );
        assert!(c.uses_volume("pgdata"));
        assert!(!c.uses_volume("other"));
        assert!(!container(r#"{"Id":"b"}"#).uses_volume("pgdata"));
    }

    // --------------------------------------------------------------- prune

    #[test]
    fn parses_volume_prune() {
        let r = parse_prune(br#"{"VolumesDeleted":["a","b"],"SpaceReclaimed":2097152}"#).unwrap();
        assert_eq!(r, PruneReport { deleted: 2, untagged: 0, space_reclaimed: 2_097_152 });
        assert_eq!(r.volumes_summary(), "removed 2 volumes, reclaimed 2.0 MiB");

        let none = parse_prune(br#"{"VolumesDeleted":null,"SpaceReclaimed":0}"#).unwrap();
        assert_eq!(none.volumes_summary(), "nothing to prune: no unused volumes");
    }

    #[test]
    fn parses_image_prune() {
        let r = parse_prune(
            br#"{"ImagesDeleted":[{"Untagged":"old:1"},{"Deleted":"sha256:i"},{"Deleted":"sha256:l1"}],
                 "SpaceReclaimed":1536}"#,
        )
        .unwrap();
        assert_eq!(r, PruneReport { deleted: 2, untagged: 1, space_reclaimed: 1536 });
        assert_eq!(r.images_summary(), "untagged 1, deleted 2 images/layers, reclaimed 1.5 KiB");

        let none = parse_prune(br#"{"ImagesDeleted":null,"SpaceReclaimed":0}"#).unwrap();
        assert_eq!(none.images_summary(), "nothing to prune: no unused images");
    }

    #[test]
    fn encodes_prune_filters() {
        assert_eq!(encode_query(r#"{"all":["true"]}"#), "%7B%22all%22%3A%5B%22true%22%5D%7D");
        assert_eq!(encode_query("a-b_c.d~"), "a-b_c.d~");
    }

    // ---------------------------------------------------------------- logs

    fn frame(stream: u8, payload: &str) -> Vec<u8> {
        let mut f = vec![stream, 0, 0, 0];
        f.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        f.extend_from_slice(payload.as_bytes());
        f
    }

    const TS: &str = "2026-11-30T23:24:28.123456789Z";

    fn ll(stream: LogStream, ts: Option<&str>, text: &str) -> LogLine {
        LogLine { stream, timestamp: ts.map(str::to_owned), text: text.into() }
    }

    #[test]
    fn decodes_multiplexed_frames_with_timestamps() {
        let mut d = LogDecoder::new(false);
        let mut data = frame(1, &format!("{TS} hello\n"));
        data.extend(frame(2, &format!("{TS} oops\r\n")));
        data.extend(frame(0, &format!("{TS} echoed\n")));
        assert_eq!(
            d.push(&data),
            vec![
                ll(LogStream::Stdout, Some(TS), "hello"),
                ll(LogStream::Stderr, Some(TS), "oops"),
                ll(LogStream::Stdout, Some(TS), "echoed"),
            ]
        );
        assert!(d.finish().is_empty());
    }

    #[test]
    fn frames_split_at_every_byte_still_decode() {
        let mut data = frame(1, &format!("{TS} first\n"));
        data.extend(frame(2, &format!("{TS} second\n")));
        let mut d = LogDecoder::new(false);
        let lines: Vec<LogLine> = data.chunks(1).flat_map(|b| d.push(b)).collect();
        assert_eq!(
            lines,
            vec![ll(LogStream::Stdout, Some(TS), "first"), ll(LogStream::Stderr, Some(TS), "second")]
        );
    }

    #[test]
    fn long_line_across_messages_keeps_first_timestamp() {
        let later = "2026-11-30T23:24:29.000000000Z";
        let mut d = LogDecoder::new(false);
        let mut data = frame(1, &format!("{TS} part one, "));
        data.extend(frame(1, &format!("{later} part two\n")));
        assert_eq!(d.push(&data), vec![ll(LogStream::Stdout, Some(TS), "part one, part two")]);
    }

    #[test]
    fn interleaved_streams_keep_separate_partial_lines() {
        let mut d = LogDecoder::new(false);
        let mut data = frame(1, &format!("{TS} out-a "));
        data.extend(frame(2, &format!("{TS} err\n")));
        data.extend(frame(1, &format!("{TS} out-b\n")));
        assert_eq!(
            d.push(&data),
            vec![ll(LogStream::Stderr, Some(TS), "err"), ll(LogStream::Stdout, Some(TS), "out-a out-b")]
        );
    }

    #[test]
    fn finish_flushes_unterminated_line() {
        let mut d = LogDecoder::new(false);
        assert!(d.push(&frame(1, &format!("{TS} no newline"))).is_empty());
        assert_eq!(d.finish(), vec![ll(LogStream::Stdout, Some(TS), "no newline")]);
        assert!(d.finish().is_empty(), "flushed only once");
    }

    #[test]
    fn several_lines_in_one_message() {
        let mut d = LogDecoder::new(false);
        let lines = d.push(&frame(1, &format!("{TS} a\nb\n")));
        assert_eq!(lines, vec![ll(LogStream::Stdout, Some(TS), "a"), ll(LogStream::Stdout, None, "b")]);
    }

    #[test]
    fn decodes_raw_tty_stream() {
        let mut d = LogDecoder::new(true);
        let raw = format!("{TS} prompt> ls\r\n{TS} file.txt\r\n{TS} partial");
        let lines: Vec<LogLine> = raw.as_bytes().chunks(7).flat_map(|c| d.push(c)).collect();
        assert_eq!(
            lines,
            vec![ll(LogStream::Stdout, Some(TS), "prompt> ls"), ll(LogStream::Stdout, Some(TS), "file.txt")]
        );
        assert_eq!(d.finish(), vec![ll(LogStream::Stdout, Some(TS), "partial")]);
    }

    #[test]
    fn invalid_utf8_is_replaced_not_fatal() {
        let mut d = LogDecoder::new(false);
        let mut f = vec![1, 0, 0, 0, 0, 0, 0, 4];
        f.extend_from_slice(&[b'a', 0xff, b'b', b'\n']);
        assert_eq!(d.push(&f), vec![ll(LogStream::Stdout, None, "a\u{fffd}b")]);
    }

    #[test]
    fn runaway_lines_are_capped() {
        let mut d = LogDecoder::new(true);
        let big = "x".repeat(MAX_LINE + 100);
        d.push(big.as_bytes());
        let lines = d.push(b"\n");
        assert_eq!(lines[0].text.len(), MAX_LINE);
    }

    #[test]
    fn splits_only_real_timestamps() {
        assert_eq!(split_timestamp(format!("{TS} x").as_bytes()), (Some(TS.to_string()), &b"x"[..]));
        let offset = "2026-11-30T23:24:28.123+01:00";
        assert_eq!(split_timestamp(format!("{offset} y").as_bytes()).0.as_deref(), Some(offset));
        assert_eq!(split_timestamp(b"GET /health 200").0, None);
        assert_eq!(split_timestamp(b"2026 was a good year").0, None);
        assert_eq!(split_timestamp(b"nospace").0, None);
    }

    /// Streams a real container's stdout and stderr, then stops via the flag.
    #[test]
    #[ignore]
    fn streams_real_container_logs() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let home = std::env::var("HOME").unwrap();
        let sock = PathBuf::from(home).join(".colima/default/docker.sock");
        let out = std::process::Command::new("docker")
            .args(["run", "-d", "--rm", "--name", "colima-ui-logs", "alpine:latest", "sh", "-c",
                   "echo out-1; echo err-1 >&2; sleep 1; echo out-2; sleep 300"])
            .output()
            .unwrap();
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert!(!id.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));

        let stop = AtomicBool::new(false);
        let mut seen: Vec<LogLine> = Vec::new();
        let started = std::time::Instant::now();
        stream_logs(&sock, &id, None, &stop, |lines| {
            seen.extend(lines);
            if seen.iter().any(|l| l.text == "out-2") || started.elapsed() > Duration::from_secs(10) {
                stop.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
        let _ = container_action(&sock, &id, ContainerAction::Remove);

        // stdout and stderr are separate pipes, so only per-stream order is guaranteed.
        let of = |stream| seen.iter().filter(|l| l.stream == stream).map(|l| l.text.as_str()).collect::<Vec<_>>();
        assert_eq!(of(LogStream::Stdout), ["out-1", "out-2"]);
        assert_eq!(of(LogStream::Stderr), ["err-1"]);
        assert!(seen.iter().all(|l| l.timestamp.is_some()));
    }

    /// A TTY container's raw stream, ending on its own when the container exits.
    #[test]
    #[ignore]
    fn streams_tty_container_until_exit() {
        use std::sync::atomic::AtomicBool;
        let home = std::env::var("HOME").unwrap();
        let sock = PathBuf::from(home).join(".colima/default/docker.sock");
        let out = std::process::Command::new("docker")
            .args(["run", "-d", "-t", "--name", "colima-ui-tty", "alpine:latest", "sh", "-c",
                   "echo one; echo two >&2; sleep 1"])
            .output()
            .unwrap();
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert!(!id.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(container_tty(&sock, &id).unwrap());

        let mut seen = Vec::new();
        stream_logs(&sock, &id, Some(100), &AtomicBool::new(false), |l| seen.extend(l)).unwrap();
        let _ = container_action(&sock, &id, ContainerAction::Remove);
        let texts: Vec<_> = seen.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["one", "two"], "TTY merges stderr into stdout");
    }

    #[test]
    fn dechunks() {
        assert_eq!(dechunk(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n").unwrap(), b"abcde");
    }

    /// Hits the real default Colima socket: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn lists_from_default_profile() {
        let home = std::env::var("HOME").unwrap();
        let sock = PathBuf::from(home).join(".colima/default/docker.sock");
        let list = list(&sock, true).expect("list containers");
        for c in &list {
            println!("{} | {} | {} | {}", c.name(), c.image, c.status, c.ports_label());
        }
    }

    /// Full lifecycle against the real daemon using a throwaway container.
    #[test]
    #[ignore]
    fn lifecycle_actions() {
        let home = std::env::var("HOME").unwrap();
        let sock = PathBuf::from(home).join(".colima/default/docker.sock");
        let out = std::process::Command::new("docker")
            .args(["run", "-d", "--name", "colima-ui-lifecycle", "alpine:latest", "sleep", "300"])
            .output()
            .unwrap();
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert!(!id.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));

        let state = |id: &str| {
            list(&sock, true)
                .unwrap()
                .into_iter()
                .find(|c| c.id == id)
                .map(|c| c.state)
        };
        assert_eq!(state(&id).as_deref(), Some("running"));
        container_action(&sock, &id, ContainerAction::Stop).unwrap();
        assert_eq!(state(&id).as_deref(), Some("exited"));
        // 304 "already stopped" must not be an error.
        container_action(&sock, &id, ContainerAction::Stop).unwrap();
        container_action(&sock, &id, ContainerAction::Start).unwrap();
        assert_eq!(state(&id).as_deref(), Some("running"));
        container_action(&sock, &id, ContainerAction::Restart).unwrap();
        assert_eq!(state(&id).as_deref(), Some("running"));
        // Force-remove while running.
        container_action(&sock, &id, ContainerAction::Remove).unwrap();
        assert_eq!(state(&id), None);
        // Errors surface Docker's message.
        let err = container_action(&sock, &id, ContainerAction::Remove).unwrap_err();
        println!("expected error: {err}");
        assert!(err.to_string().contains("404"));
    }

    /// Pull-tag-delete round trip against the real daemon: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn image_tag_and_remove() {
        let home = std::env::var("HOME").unwrap();
        let sock = PathBuf::from(home).join(".colima/default/docker.sock");
        let docker = |args: &[&str]| {
            let out = std::process::Command::new("docker").args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        };
        docker(&["pull", "alpine:latest"]);
        docker(&["tag", "alpine:latest", "colima-ui-test:a"]);
        docker(&["tag", "alpine:latest", "colima-ui-test:b"]);

        let rows: Vec<ImageRow> = images(&sock).unwrap().iter().flat_map(Image::rows).collect();
        assert!(rows.iter().any(|r| r.reference == "colima-ui-test:a"));

        // Other tags remain, so only the tag goes.
        let r = remove_image(&sock, "colima-ui-test:a").unwrap();
        assert_eq!((r.untagged.as_slice(), r.deleted), (&["colima-ui-test:a".to_string()][..], 0));
        let r = remove_image(&sock, "colima-ui-test:b").unwrap();
        assert_eq!(r.deleted, 0, "alpine:latest still tags the image");

        let rows: Vec<ImageRow> = images(&sock).unwrap().iter().flat_map(Image::rows).collect();
        assert!(!rows.iter().any(|r| r.repository == "colima-ui-test"));
        assert!(remove_image(&sock, "colima-ui-test:a").unwrap_err().to_string().contains("404"));
    }

    /// Create-list-remove a named volume against the real daemon. Deliberately
    /// doesn't prune: that would delete the user's own unused volumes.
    #[test]
    #[ignore]
    fn volume_create_list_remove() {
        let home = std::env::var("HOME").unwrap();
        let sock = PathBuf::from(home).join(".colima/default/docker.sock");
        let name = "colima-ui-test-vol";
        let out = std::process::Command::new("docker")
            .args(["volume", "create", name])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));

        let v = volumes(&sock).unwrap();
        let mine = v.iter().find(|v| v.name == name).expect("listed");
        assert!(!mine.is_anonymous());
        assert!(volume_sizes(&sock).unwrap().contains_key(name));

        remove_volume(&sock, name).unwrap();
        assert!(!volumes(&sock).unwrap().iter().any(|v| v.name == name));
        assert!(remove_volume(&sock, name).unwrap_err().to_string().contains("404"));
    }

    /// Two real samples from a running container: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn live_stats_from_running_container() {
        let home = std::env::var("HOME").unwrap();
        let sock = PathBuf::from(home).join(".colima/default/docker.sock");
        let out = std::process::Command::new("docker")
            .args(["run", "-d", "--rm", "--name", "colima-ui-stats", "alpine:latest",
                   "sh", "-c", "while :; do :; done"])
            .output()
            .unwrap();
        let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert!(!id.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));

        let first = stats(&sock, &id).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        let second = stats(&sock, &id).unwrap();
        let _ = container_action(&sock, &id, ContainerAction::Remove);

        let s = compute_stats(Some(&first), &second, 2.0);
        println!("{s:?}");
        let cpu = s.cpu_percent.expect("cpu after two samples");
        assert!(cpu > 50.0, "busy loop should use most of a core, got {cpu}");
        assert!(s.mem_used > 0 && s.mem_limit > 0);
    }
}
