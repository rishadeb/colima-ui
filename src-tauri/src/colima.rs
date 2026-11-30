//! Thin wrapper around the `colima` CLI and the per-profile `colima.yaml`.
//!
//! Colima has no stable API, so everything goes through the CLI
//! (`colima list --json`, `colima status --json`, `colima start|stop`) and the
//! profile config file at `~/.colima/<profile>/colima.yaml`.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use serde::{Deserialize, Serialize};

/// One entry of `colima list --json` (the command prints one JSON object per line).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Profile {
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub cpus: u32,
    #[serde(default)]
    pub memory: u64,
    #[serde(default)]
    pub disk: u64,
    #[serde(default)]
    pub runtime: String,
    #[serde(default)]
    pub address: Option<String>,
}

impl Profile {
    pub fn is_running(&self) -> bool {
        self.status.eq_ignore_ascii_case("running")
    }
}

/// `colima status --json` – only available while the VM is running.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Status {
    #[serde(default)]
    pub driver: String,
    #[serde(default)]
    pub mount_type: String,
    #[serde(default)]
    pub docker_socket: Option<String>,
    #[serde(default)]
    pub containerd_socket: Option<String>,
    #[serde(default)]
    pub ip_address: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Mount {
    pub location: String,
    pub writable: bool,
}

/// The subset of `colima.yaml` this app lets the user edit.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct VmConfig {
    pub cpu: u32,
    /// GiB
    pub memory: u32,
    /// GiB
    pub disk: u32,
    pub vm_type: String,
    pub mount_type: String,
    pub runtime: String,
    pub kubernetes: bool,
    pub mounts: Vec<Mount>,
}

fn colima() -> Command {
    let mut cmd = Command::new("colima");
    // GUI apps launched from Finder get a minimal PATH; make Homebrew visible.
    let path = std::env::var("PATH").unwrap_or_default();
    cmd.env("PATH", format!("/opt/homebrew/bin:/usr/local/bin:{path}"));
    cmd
}

fn colima_home() -> PathBuf {
    if let Ok(home) = std::env::var("COLIMA_HOME") {
        return PathBuf::from(home);
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".colima")
}

pub fn config_path(profile: &str) -> PathBuf {
    colima_home().join(profile).join("colima.yaml")
}

pub fn list() -> Result<Vec<Profile>> {
    let out = colima()
        .args(["list", "--json"])
        .output()
        .context("failed to run `colima` – is it installed and on PATH?")?;
    if !out.status.success() {
        return Err(anyhow!(
            "colima list failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).with_context(|| format!("unexpected output: {l}")))
        .collect()
}

pub fn status(profile: &str) -> Option<Status> {
    let out = colima()
        .args(["status", "--profile", profile, "--json"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

pub fn read_config(profile: &str) -> Result<VmConfig> {
    read_config_at(&config_path(profile))
}

pub fn read_config_at(path: &Path) -> Result<VmConfig> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    parse_config(&text)
}

/// Extracts the editable fields from `colima.yaml` text. Missing keys fall
/// back to Colima's own defaults.
pub fn parse_config(text: &str) -> Result<VmConfig> {
    let v: serde_yaml::Value = serde_yaml::from_str(text)?;

    // Colima accepts fractional GiB (e.g. `memory: 2.5`); round up rather than
    // silently falling back to the default.
    let num = |key: &str, default: u64| {
        v.get(key)
            .and_then(|x| x.as_u64().or_else(|| x.as_f64().map(|f| f.ceil() as u64)))
            .unwrap_or(default)
    };
    let string = |key: &str, default: &str| {
        v.get(key)
            .and_then(|x| x.as_str())
            .unwrap_or(default)
            .to_string()
    };

    let mounts = v
        .get("mounts")
        .and_then(|m| m.as_sequence())
        .map(|seq| {
            seq.iter()
                .filter_map(|m| {
                    Some(Mount {
                        location: m.get("location")?.as_str()?.to_string(),
                        writable: m.get("writable").and_then(|w| w.as_bool()).unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(VmConfig {
        cpu: num("cpu", 2) as u32,
        memory: num("memory", 2) as u32,
        disk: num("disk", 100) as u32,
        vm_type: string("vmType", "vz"),
        mount_type: string("mountType", "virtiofs"),
        runtime: string("runtime", "docker"),
        kubernetes: v
            .get("kubernetes")
            .and_then(|k| k.get("enabled"))
            .and_then(|e| e.as_bool())
            .unwrap_or(false),
        mounts,
    })
}

/// Writes the editable fields back into `colima.yaml`, keeping every other key.
/// A one-time backup is written to `colima.yaml.bak` because serde drops comments.
pub fn write_config(profile: &str, cfg: &VmConfig) -> Result<()> {
    write_config_at(&config_path(profile), cfg)
}

pub fn write_config_at(path: &Path, cfg: &VmConfig) -> Result<()> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    // Validate before touching anything on disk.
    let updated = apply_config(&text, cfg)?;
    let backup = path.with_extension("yaml.bak");
    if !backup.exists() {
        std::fs::write(&backup, &text)?;
    }
    std::fs::write(path, updated)?;
    Ok(())
}

/// Returns `text` with the editable fields replaced by `cfg`; every other key
/// (network, docker daemon config, provision scripts, …) is preserved.
pub fn apply_config(text: &str, cfg: &VmConfig) -> Result<String> {
    use serde_yaml::{Mapping, Value};

    let mut v: Value = serde_yaml::from_str(text)?;
    let map = v
        .as_mapping_mut()
        .ok_or_else(|| anyhow!("colima.yaml is not a mapping"))?;
    map.insert("cpu".into(), cfg.cpu.into());
    map.insert("memory".into(), cfg.memory.into());
    map.insert("disk".into(), cfg.disk.into());
    map.insert("mountType".into(), cfg.mount_type.clone().into());

    let k8s = map
        .entry("kubernetes".into())
        .or_insert_with(|| Value::Mapping(Mapping::new()));
    // `kubernetes: null` (or any non-mapping) would otherwise swallow the change.
    if !k8s.is_mapping() {
        *k8s = Value::Mapping(Mapping::new());
    }
    if let Some(k8s) = k8s.as_mapping_mut() {
        k8s.insert("enabled".into(), cfg.kubernetes.into());
    }

    let mounts: Vec<Value> = cfg
        .mounts
        .iter()
        .map(|m| {
            let mut entry = Mapping::new();
            entry.insert("location".into(), m.location.clone().into());
            entry.insert("writable".into(), m.writable.into());
            Value::Mapping(entry)
        })
        .collect();
    map.insert("mounts".into(), Value::Sequence(mounts));

    Ok(serde_yaml::to_string(&v)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Start,
    Stop,
    Restart,
}

impl Action {
    pub fn verb(self) -> &'static str {
        match self {
            Action::Start => "start",
            Action::Stop => "stop",
            Action::Restart => "restart",
        }
    }
}

/// Receives each output line of a running `colima` command.
pub type LineSink = Arc<dyn Fn(String) + Send + Sync>;

/// Runs `colima <action> <profile>`, passing every output line to `on_line`.
/// Blocking: call from a background thread.
pub fn run_action(action: Action, profile: &str, on_line: LineSink) -> Result<()> {
    on_line(format!("$ colima {} {}", action.verb(), profile));
    let mut child = colima()
        .args([action.verb(), profile])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn colima")?;

    let pump = |reader: Box<dyn std::io::Read + Send>, sink: LineSink| {
        std::thread::spawn(move || {
            for line in BufReader::new(reader).lines().map_while(Result::ok) {
                sink(line);
            }
        })
    };
    let out = pump(Box::new(child.stdout.take().unwrap()), on_line.clone());
    let err = pump(Box::new(child.stderr.take().unwrap()), on_line);

    let status = child.wait()?;
    let _ = out.join();
    let _ = err.join();
    if status.success() {
        Ok(())
    } else {
        Err(anyhow!("colima {} exited with {}", action.verb(), status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed copy of a real Colima 0.10 `colima.yaml`, comments included.
    const SAMPLE: &str = r#"
# Number of CPUs to be allocated to the virtual machine.
cpu: 4
disk: 120
memory: 8
arch: aarch64
runtime: docker
hostname: colima
kubernetes:
  enabled: true
  version: v1.35.0+k3s1
  k3sArgs:
    - --disable=traefik
network:
  address: false
  mode: shared
  dnsHosts: {}
docker:
  insecure-registries:
    - registry.local:5000
vmType: vz
mountType: virtiofs
mountInotify: false
mounts:
  - location: ~/code
    writable: true
  - location: /Volumes/Data
    writable: false
provision:
  - mode: system
    script: echo hello
"#;

    fn sample_config() -> VmConfig {
        parse_config(SAMPLE).unwrap()
    }

    // ------------------------------------------------------------- reading

    #[test]
    fn parses_all_editable_fields() {
        let c = sample_config();
        assert_eq!(c.cpu, 4);
        assert_eq!(c.memory, 8);
        assert_eq!(c.disk, 120);
        assert_eq!(c.vm_type, "vz");
        assert_eq!(c.mount_type, "virtiofs");
        assert_eq!(c.runtime, "docker");
        assert!(c.kubernetes);
        assert_eq!(
            c.mounts,
            vec![
                Mount { location: "~/code".into(), writable: true },
                Mount { location: "/Volumes/Data".into(), writable: false },
            ]
        );
    }

    #[test]
    fn missing_keys_fall_back_to_colima_defaults() {
        for text in ["", "{}", "hostname: colima\n"] {
            let c = parse_config(text).unwrap();
            assert_eq!(
                c,
                VmConfig {
                    cpu: 2,
                    memory: 2,
                    disk: 100,
                    vm_type: "vz".into(),
                    mount_type: "virtiofs".into(),
                    runtime: "docker".into(),
                    kubernetes: false,
                    mounts: vec![],
                },
                "input: {text:?}"
            );
        }
    }

    #[test]
    fn fractional_memory_rounds_up_instead_of_resetting() {
        let c = parse_config("memory: 2.5\ncpu: 3\n").unwrap();
        assert_eq!(c.memory, 3);
        assert_eq!(c.cpu, 3);
    }

    #[test]
    fn mount_without_writable_is_read_only() {
        let c = parse_config("mounts:\n  - location: /tmp/a\n").unwrap();
        assert_eq!(c.mounts, vec![Mount { location: "/tmp/a".into(), writable: false }]);
    }

    #[test]
    fn mount_without_location_is_skipped() {
        let c = parse_config(
            "mounts:\n  - writable: true\n  - location: /tmp/b\n    writable: true\n",
        )
        .unwrap();
        assert_eq!(c.mounts, vec![Mount { location: "/tmp/b".into(), writable: true }]);
    }

    #[test]
    fn null_and_empty_mounts_mean_no_custom_mounts() {
        assert!(parse_config("mounts: []\n").unwrap().mounts.is_empty());
        assert!(parse_config("mounts:\n").unwrap().mounts.is_empty());
    }

    #[test]
    fn kubernetes_defaults_to_disabled() {
        assert!(!parse_config("kubernetes:\n  version: v1\n").unwrap().kubernetes);
        assert!(!parse_config("kubernetes: null\n").unwrap().kubernetes);
    }

    #[test]
    fn invalid_yaml_is_an_error() {
        assert!(parse_config("cpu: [unclosed").is_err());
    }

    // ------------------------------------------------------------- writing

    #[test]
    fn apply_round_trips_edited_fields() {
        let mut c = sample_config();
        c.cpu = 6;
        c.memory = 12;
        c.disk = 200;
        c.mount_type = "sshfs".into();
        c.kubernetes = false;
        c.mounts = vec![Mount { location: "/Users/me/src".into(), writable: true }];

        let out = apply_config(SAMPLE, &c).unwrap();
        assert_eq!(parse_config(&out).unwrap(), c);
    }

    #[test]
    fn apply_preserves_keys_the_app_does_not_manage() {
        let mut c = sample_config();
        c.cpu = 1;
        let out: serde_yaml::Value =
            serde_yaml::from_str(&apply_config(SAMPLE, &c).unwrap()).unwrap();
        let before: serde_yaml::Value = serde_yaml::from_str(SAMPLE).unwrap();

        for key in ["arch", "hostname", "network", "docker", "provision", "mountInotify", "vmType", "runtime"] {
            assert_eq!(out.get(key), before.get(key), "key {key} changed");
        }
        // Nested kubernetes settings other than `enabled` survive too.
        assert_eq!(out["kubernetes"]["version"], before["kubernetes"]["version"]);
        assert_eq!(out["kubernetes"]["k3sArgs"], before["kubernetes"]["k3sArgs"]);
    }

    #[test]
    fn apply_with_unchanged_config_is_semantically_identical() {
        let out = apply_config(SAMPLE, &sample_config()).unwrap();
        let a: serde_yaml::Value = serde_yaml::from_str(SAMPLE).unwrap();
        let b: serde_yaml::Value = serde_yaml::from_str(&out).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn apply_creates_kubernetes_section_when_absent() {
        let mut c = parse_config("cpu: 2\n").unwrap();
        c.kubernetes = true;
        let out = apply_config("cpu: 2\n", &c).unwrap();
        assert!(parse_config(&out).unwrap().kubernetes);
    }

    #[test]
    fn apply_enables_kubernetes_when_section_is_null() {
        let mut c = parse_config("kubernetes: null\n").unwrap();
        c.kubernetes = true;
        let out = apply_config("kubernetes: null\n", &c).unwrap();
        assert!(parse_config(&out).unwrap().kubernetes);
    }

    #[test]
    fn apply_writes_empty_mounts_as_empty_list() {
        let mut c = sample_config();
        c.mounts.clear();
        let v: serde_yaml::Value =
            serde_yaml::from_str(&apply_config(SAMPLE, &c).unwrap()).unwrap();
        assert_eq!(v["mounts"], serde_yaml::Value::Sequence(vec![]));
    }

    #[test]
    fn apply_rejects_non_mapping_documents() {
        let c = parse_config("").unwrap();
        assert!(apply_config("- just\n- a list\n", &c).is_err());
        assert!(apply_config("cpu: [unclosed", &c).is_err());
    }

    // -------------------------------------------------------- file handling

    #[test]
    fn write_backs_up_original_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("colima.yaml");
        let backup = dir.path().join("colima.yaml.bak");
        std::fs::write(&path, SAMPLE).unwrap();

        let mut c = sample_config();
        c.cpu = 8;
        write_config_at(&path, &c).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), SAMPLE, "backup is the original");
        assert_eq!(read_config_at(&path).unwrap().cpu, 8);

        // A second save must not overwrite the pristine backup.
        c.cpu = 1;
        write_config_at(&path, &c).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), SAMPLE);
        assert_eq!(read_config_at(&path).unwrap().cpu, 1);
    }

    #[test]
    fn write_to_missing_file_fails_without_creating_anything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("colima.yaml");
        let c = parse_config("").unwrap();
        let err = write_config_at(&path, &c).unwrap_err();
        assert!(format!("{err:#}").contains("cannot read"));
        assert!(!path.exists());
        assert!(!dir.path().join("colima.yaml.bak").exists());
    }

    #[test]
    fn write_leaves_invalid_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("colima.yaml");
        std::fs::write(&path, "cpu: [unclosed").unwrap();
        assert!(write_config_at(&path, &parse_config("").unwrap()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "cpu: [unclosed");
        assert!(!dir.path().join("colima.yaml.bak").exists());
    }

    #[test]
    fn read_missing_file_mentions_path() {
        let err = read_config_at(Path::new("/nonexistent/colima.yaml")).unwrap_err();
        assert!(format!("{err:#}").contains("/nonexistent/colima.yaml"));
    }
}
