# Colima UI

A native macOS desktop app for administering [Colima](https://github.com/abiosoft/colima), built with [Tauri 2](https://v2.tauri.app/): a Rust backend and a React + TypeScript frontend.
The layout is inspired by Podman Desktop, and it uses a green-accented palette with dark mode as the default and a light mode toggle.

![Colima UI: Dashboard, Containers, Images, Volumes, Settings and Logs](docs/colima-ui-tabs.gif)

*A quick tour of the tabs ([MP4 version](docs/colima-ui-tabs.mp4)).*

## Features

- **Header**: profile switcher, VM status, Start / Stop / Restart, Refresh. Status refreshes every 5 s.
- **Dashboard**: status, CPU, memory and disk tiles; VM details (VM type, driver, mount type, Kubernetes, IP); Docker and containerd socket paths; current mounts.
- **Containers**: talks to the Docker Engine API over the Colima socket.
  - **List** view: name, image, status and ports. Per-row Start / Stop / Restart / Remove (Remove asks for confirmation). A "Show stopped" toggle.
  - **Logs**: click a container row (or its Logs button) to open a live `docker logs -f` view. Choose how much history to load (last 100 to all lines); stderr is shown in red. It has a filter box, plus timestamp, wrap and follow toggles; scroll up to pause following. Reconnect appears when the stream ends (e.g. the container stopped). Up to 10,000 lines are kept, and Esc returns to the list.
  - **Stats** view: live bars for CPU, memory, disk I/O and network I/O for each running container, updated every 2 s.
- **Images**: one row per tag (like `docker images`) with ID, age, size and the containers using it, plus a filter box. Delete asks for confirmation and works like `docker rmi` without `-f`: it removes the tag, and removes the image only with its last tag. Docker refuses to delete an image that a container (even a stopped one) still uses. **Prune…** removes dangling images, or, with "All unused images" ticked, every image no container uses (`docker image prune [--all]`).
- **Volumes**: name (with anonymous and Compose project badges), driver, age, size and the containers using each volume, plus a filter box. Sizes are measured when the page opens and on Refresh, because Docker has to walk every volume to compute them. Remove asks for confirmation first, and Docker refuses while a container still uses the volume. **Prune…** removes unused anonymous volumes, or, with "Include named volumes" ticked, every unused volume (`docker volume prune [--all]`).
- **Settings**: CPU, memory and disk steppers (disk can only grow), mount type, Kubernetes toggle, and mounts with a per-folder read/write toggle and a folder picker. "Save" or "Save & restart" writes the profile's `colima.yaml`.
- **Logs**: live output from VM and container actions.
- **Menu bar**: a status item shows the VM state and has Start / Stop / Restart. Closing the window keeps the app running in the menu bar; use Quit there (or ⌘Q) to exit.

## Requirements

- macOS 11+ (Apple Silicon or Intel)
- Rust 1.85+ (edition 2024), installed with [rustup](https://rustup.rs)
- Node.js 20+ and npm
- Xcode **Command Line Tools** (`xcode-select --install`)
- [Colima](https://github.com/abiosoft/colima) on `PATH`, e.g. `brew install colima docker`. The app also looks in `/opt/homebrew/bin` and `/usr/local/bin`, so it works when launched from Finder.

## Build and run

```sh
npm install
npm run tauri dev       # dev build with hot reload for the frontend
npm run tauri build     # release bundle: src-tauri/target/release/bundle/{macos,dmg}
```

To regenerate the app and menu-bar icons from `assets/*.svg`, run `npm run icons`.

## Tests

The backend tests live in the Rust crate:

```sh
cd src-tauri
cargo test                          # unit tests only; no Colima or Docker needed
cargo test -- --include-ignored     # also run the integration tests
cargo test docker::                 # run one module's tests
```

The **unit tests** run anywhere. They cover:
- reading and writing `colima.yaml`, using temporary files rather than your real config
- parsing Docker API responses, including chunked bodies and error messages
- container helpers (names, short IDs, ports, running state, socket path)
- stats calculations (CPU %, I/O rates, counter resets) and byte formatting

The **integration tests** are marked `#[ignore]` and need:
- the `default` Colima profile running with the docker runtime
- the `alpine:latest` image (pulled automatically on first run)

They create throwaway containers named `colima-ui-*`, list them, run stop, start, restart and remove on them, take live stats, and remove them when done.

`npm run build` type-checks and bundles the frontend.

## How it talks to Colima and Docker

| Need               | Mechanism                                                        |
|--------------------|------------------------------------------------------------------|
| Profiles           | `colima list --json` (one JSON object per line)                  |
| Live VM status     | `colima status --profile <p> --json`                             |
| VM start/stop      | `colima start\|stop\|restart <p>`, output streamed to Logs        |
| VM configuration   | `~/.colima/<p>/colima.yaml` (honours `COLIMA_HOME`)              |
| Containers         | `GET /containers/json` over the Docker socket                    |
| Container actions  | `POST /containers/{id}/start\|stop\|restart`, `DELETE /containers/{id}?force=true` |
| Images             | `GET /images/json`, `DELETE /images/{repo:tag or id}`             |
| Image prune        | `POST /images/prune` (`filters={"dangling":["false"]}` for all unused) |
| Volumes            | `GET /volumes`, sizes from `GET /system/df?type=volume`, `DELETE /volumes/{name}` |
| Volume prune       | `POST /volumes/prune` (`filters={"all":["true"]}` to include named) |
| Container logs     | `GET /containers/{id}/logs?follow=1&timestamps=1&tail=N`, streamed and demultiplexed (TTY from `GET /containers/{id}/json`) |
| Container stats    | `GET /containers/{id}/stats?stream=false&one-shot=true`          |

The Docker client is a small HTTP/1.0 client over a Unix socket (`src-tauri/src/docker.rs`), with no extra dependencies.
It uses the socket that `colima status` reports, falling back to `~/.colima/<profile>/docker.sock`.

Saving settings rewrites `colima.yaml` and keeps every key the app doesn't manage.
YAML comments are lost, so the original file is backed up once to `colima.yaml.bak`.
Mount changes take effect after the VM restarts.

## Project layout

```
src-tauri/                 Rust backend
  src/main.rs              commands, window lifecycle (close hides to menu bar)
  src/state.rs             shared state, refresh + stats pollers, VM/container actions, events
  src/tray.rs              menu-bar status item
  src/colima.rs            colima CLI + colima.yaml read/write
  src/docker.rs            Docker Engine API client, stats maths, formatting
  tauri.conf.json          window, bundle and security config
  capabilities/            permissions granted to the window
src/                       React frontend
  App.tsx                  layout, sidebar, header, banner; mirrors backend state
  api.ts                   typed command/event wrappers and shared types
  ui.tsx                   card / stat / pill / bar / status-dot widgets
  styles.css               palette (dark default, light variant) and layout
  views/                   Dashboard, Containers, ContainerLogs, Stats, Images, Volumes, Settings, Logs
assets/                    icon sources (SVG)
```

The backend owns polling: it refreshes every 5 s and emits a `snapshot` event, so the window and the menu bar always agree.
While the Stats view is visible it also samples container stats every 2 s and emits `stats`.
`colima start|stop|restart` output streams to the frontend as `log` events.
Container logs use a per-view Tauri `Channel`: each open log view has its own background thread, which stops when the view closes.
