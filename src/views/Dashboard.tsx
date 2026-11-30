import { gib, isRunning, type Profile, type Snapshot } from "../api";
import { Card, Dot, Kv, Stat } from "../ui";

const orDash = (s: string | null | undefined) => (s ? s : "—");

export default function Dashboard({ snap, profile }: { snap: Snapshot; profile: Profile | undefined }) {
  if (!profile) {
    return (
      <>
        <h1 className="heading">No Colima VM found</h1>
        <p className="paragraph">
          Click “Create &amp; start” to create the default profile with Colima's defaults (2 CPU, 2 GiB
          memory, 100 GiB disk).
        </p>
      </>
    );
  }

  const running = isRunning(profile);
  const status = snap.status;
  const config = snap.config;

  return (
    <>
      <div className="row">
        <Dot on={running} size={12} />
        <h1 className="heading">Overview</h1>
        <span className="hint">profile “{profile.name}”</span>
      </div>

      <div className="stats-row">
        <Stat label="Status" value={profile.status} />
        <Stat label="CPUs" value={profile.cpus} />
        <Stat label="Memory" value={gib(profile.memory)} />
        <Stat label="Disk" value={gib(profile.disk)} />
      </div>

      <Card title="Virtual machine">
        <Kv k="Runtime" v={orDash(profile.runtime)} />
        <Kv k="Architecture" v={orDash(profile.arch)} />
        <Kv k="VM type" v={orDash(config?.vm_type)} />
        <Kv k="Driver" v={orDash(running ? status?.driver : null)} />
        <Kv k="Mount type" v={orDash((running ? status?.mount_type : null) || config?.mount_type)} />
        <Kv k="Kubernetes" v={config?.kubernetes ? "enabled" : "disabled"} />
        <Kv k="IP address" v={orDash(status?.ip_address || profile.address)} />
      </Card>

      {running && (
        <Card title="Sockets">
          <Kv k="Docker" v={orDash(status?.docker_socket)} link />
          <Kv k="containerd" v={orDash(status?.containerd_socket)} link />
          <p className="paragraph">
            Tools that expect /var/run/docker.sock need <code>DOCKER_HOST</code> set or{" "}
            <code>docker context use colima</code>.
          </p>
        </Card>
      )}

      <Card title="Mounts">
        {!config ? (
          <p className="paragraph">colima.yaml not found</p>
        ) : config.mounts.length === 0 ? (
          <Kv k="read / write" v="$HOME (Colima default)" />
        ) : (
          config.mounts.map((m) => (
            <Kv key={m.location} k={m.writable ? "read / write" : "read only"} v={m.location} />
          ))
        )}
      </Card>
    </>
  );
}
