import type { ReactNode } from "react";
import { FolderPlus, Minus, Plus } from "lucide-react";

import { sameConfig, type Snapshot, type VmConfig } from "../api";
import { Card, Kv, Pill } from "../ui";

const MOUNT_TYPES = ["virtiofs", "sshfs", "9p"];

type Field = "cpu" | "memory" | "disk";

interface Props {
  snap: Snapshot;
  draft: VmConfig | null;
  setDraft: (d: VmConfig) => void;
  running: boolean;
  busy: boolean;
  hostCpus: number;
  onSave: (restart: boolean) => void;
  onAddMount: () => void;
}

function Setting({ label, hint, children }: { label: string; hint: string; children: ReactNode }) {
  return (
    <div className="setting">
      <div className="setting-text">
        <div className="setting-label">{label}</div>
        <p className="paragraph">{hint}</p>
      </div>
      <div style={{ flexShrink: 0 }}>{children}</div>
    </div>
  );
}

export default function Settings({ snap, draft, setDraft, running, busy, hostCpus, onSave, onAddMount }: Props) {
  const config = snap.config;
  if (!draft || !config) {
    return (
      <>
        <h1 className="heading">Settings</h1>
        <p className="paragraph">
          No configuration found. Start a VM first – Colima writes ~/.colima/&lt;profile&gt;/colima.yaml on first
          start.
        </p>
      </>
    );
  }

  const dirty = !sameConfig(draft, config);
  const update = (patch: Partial<VmConfig>) => setDraft({ ...draft, ...patch });

  const stepper = (field: Field, unit: string, min: number, max: number, step: number) => {
    const value = draft[field];
    const bump = (delta: number) => update({ [field]: Math.min(max, Math.max(min, value + delta * step)) });
    return (
      <div className="row" style={{ gap: 8 }}>
        <button className="btn icon" aria-label={`Decrease ${field}`} disabled={value <= min} onClick={() => bump(-1)}>
          <Minus size={14} />
        </button>
        <div className="stepper-value">
          {value} {unit}
        </div>
        <button className="btn icon" aria-label={`Increase ${field}`} disabled={value >= max} onClick={() => bump(1)}>
          <Plus size={14} />
        </button>
      </div>
    );
  };

  return (
    <div className="page-inner settings" style={{ margin: 0 }}>
      <div className="row">
        <h1 className="heading">Settings</h1>
        <span className="hint">profile “{snap.selected}”</span>
        <div className="spacer" />
        {dirty && (
          <>
            <span className="hint">Unsaved changes</span>
            <button className="btn" onClick={() => setDraft(config)}>
              Reset
            </button>
          </>
        )}
        <button className={`btn${running ? "" : " primary"}`} disabled={!dirty || busy} onClick={() => onSave(false)}>
          Save
        </button>
        {running && (
          <button className="btn primary" disabled={!dirty || busy} onClick={() => onSave(true)}>
            Save &amp; restart
          </button>
        )}
      </div>

      <Card title="Resources">
        <Setting label="CPUs" hint="Virtual CPUs given to the VM.">
          {stepper("cpu", "", 1, hostCpus, 1)}
        </Setting>
        <Setting label="Memory" hint="RAM in GiB.">
          {stepper("memory", "GiB", 1, 128, 1)}
        </Setting>
        {/* Colima can grow a disk but never shrink it. */}
        <Setting label="Disk" hint="Disk size in GiB. Can be grown, never shrunk.">
          {stepper("disk", "GiB", config.disk, 2048, 10)}
        </Setting>
      </Card>

      <Card title="Virtual machine">
        <Setting label="Mount type" hint="virtiofs is fastest and requires the vz VM type.">
          <div className="row gap-4">
            {MOUNT_TYPES.map((mt) => (
              <Pill
                key={mt}
                active={draft.mount_type === mt}
                // virtiofs needs the vz (Virtualization.framework) VM type.
                disabled={mt === "virtiofs" && draft.vm_type !== "vz"}
                onClick={() => update({ mount_type: mt })}
              >
                {mt}
              </Pill>
            ))}
          </div>
        </Setting>
        <Setting label="Kubernetes" hint="Run k3s inside the VM.">
          <Pill active={draft.kubernetes} onClick={() => update({ kubernetes: !draft.kubernetes })}>
            {draft.kubernetes ? "Enabled" : "Disabled"}
          </Pill>
        </Setting>
        <Setting label="VM type" hint="Fixed at creation. Delete and recreate the profile to change.">
          <span className="dim small">{draft.vm_type}</span>
        </Setting>
        <Setting label="Runtime" hint="Fixed at creation.">
          <span className="dim small">{draft.runtime}</span>
        </Setting>
      </Card>

      <Card
        title="Mounts"
        action={
          <button className="btn" onClick={onAddMount}>
            <FolderPlus size={14} />
            Add folder…
          </button>
        }
      >
        <p className="paragraph">
          Only listed host folders are visible to containers. Adding any mount replaces Colima's default writable
          $HOME mount, so add $HOME back if you still need it. Changes apply on restart.
        </p>
        {draft.mounts.length === 0 && <Kv k="read / write" v="$HOME (Colima default)" />}
        {draft.mounts.map((m, i) => (
          <div key={m.location} className="mount-row">
            <div className="mount-path truncate selectable" title={m.location}>
              {m.location}
            </div>
            <Pill
              active={m.writable}
              onClick={() =>
                update({ mounts: draft.mounts.map((x, j) => (j === i ? { ...x, writable: !x.writable } : x)) })
              }
            >
              {m.writable ? "read / write" : "read only"}
            </Pill>
            <button className="btn" onClick={() => update({ mounts: draft.mounts.filter((_, j) => j !== i) })}>
              Remove
            </button>
          </div>
        ))}
        {snap.config_path && <p className="paragraph selectable">Saved to {snap.config_path}</p>}
      </Card>
    </div>
  );
}
