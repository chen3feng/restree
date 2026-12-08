# ResTree

ResTree is a cross-platform desktop application that visualizes system-wide process
resource usage as a live treemap, in the spirit of WinDirStat.

![ResTree screenshot](docs/screenshot.png)

It presents the same process snapshot through two independent organization models:

- **Applications** — processes grouped by application (normalized executable path, or the
  outermost macOS `.app` bundle).
- **Process Tree** — the real parent/child process hierarchy.

Both views support resident memory, CPU (per-core and normalized) and, on Windows, GPU
memory per process.

## Status

Version 0.1 (MVP). Windows 10/11 is verified locally; macOS is built and tested in GitHub
Actions on `macos-latest`. Portable binaries only: there is no installer, code signing or
notarization yet.

## Features

- Live process sampling on a background thread; the UI only reads immutable snapshots.
- Squarified treemap with flat (Applications) and nested (Process Tree) layouts.
- Memory treemap (working set / resident), CPU treemap and, on Windows, a per-process GPU
  memory treemap.
- Device-level GPU memory in the status bar on Windows and macOS.
- Click to select, double-click to drill down, breadcrumb navigation.
- Hover highlighting and tooltips with name, PID, PPID, CPU, memory and executable path.
- Search by process name or PID; non-matches are dimmed.
- Right-click a rectangle to terminate or force-kill a process, application or process tree,
  with a confirmation dialog.
- Details panel with process fields and the selected application's child list.
- Dark and light themes.
- Configurable refresh interval (250–5000 ms) and pause.
- Settings persistence (view, metric, theme, interval, navigation state).

## Build and run

Prerequisites: a stable Rust toolchain (tested with 1.99) and a desktop session. On Windows
no extra system libraries are required; on macOS the standard Xcode command line tools are
enough.

```bash
cargo run --release -p restree-app
```

Run the tests and lints:

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

The release binary is written to `target/release/restree` (`restree.exe` on Windows). It is
portable: copy it and run it; there are no runtime data files next to it.

## Usage

| Control | Behavior |
| --- | --- |
| Applications / Process Tree | Switch organization model. Each view keeps its own drill-down path. |
| Metric selector | Choose the metric that determines rectangle area: memory, CPU or GPU memory. |
| Search | Filter by process name or PID; ancestors of matches stay visible. |
| Pause / Resume | Stop sampling without closing the window. |
| Light / Dark | Toggle the theme. |
| Info | Open metric semantics, accounting rules and limitations. |
| Refresh slider | Sampling interval, 250–5000 ms. |
| Breadcrumb | Navigate back up the current drill-down path. |
| Right-click | Terminate or force-kill the process, application or process tree under the cursor. |

Double-clicking a rectangle drills into that node. In the Application View this shows the
application's processes; in the Process Tree View it shows the process subtree.

## Metric semantics

**Memory** is the resident set: Working Set on Windows and Resident Memory on macOS. It is
not private bytes, private working set or physical footprint; those are deferred.

The treemap root denominator is the **sum of the represented process values**, not total
physical RAM. Shared pages can be counted in more than one process, so a rectangle means
"share of represented process memory", not exclusive physical usage. The status bar shows
total physical RAM separately.

**CPU** comes from `sysinfo` and is expressed relative to one logical CPU:

- *Per-core*: 100% means one logical CPU is fully used; values can exceed 100%.
- *Normalized*: per-core value divided by the logical CPU count; 100% means all CPUs.

The selected mode is always visible in the toolbar and the Info window.

**GPU memory** is the GPU memory the process has allocated: dedicated plus shared usage
from the Windows `GPU Process Memory` performance counters (the same source Task Manager
uses). The metric is Windows-only. macOS exposes no per-process GPU memory figure through
any public API: `rusage_info` carries physical and neural footprints but no graphics
footprint, and the `task_vm_info` graphics ledger needs a task port, which requires
entitlements. On macOS the metric is disabled in the selector and the reason is shown on
hover. Processes with no GPU allocation report zero, not "unavailable".

Independently of the per-process metric, the status bar shows device-level GPU memory in
use on both platforms: the `GPU Adapter Memory` counters on Windows and the IOKit
`IOAccelerator` `PerformanceStatistics` values on macOS. macOS does not report GPU
capacity, so only the used figure is shown there; it is a machine-wide number and cannot
be split across processes.

## Overhead

Measured on Windows 10 with the release build, a 1 s refresh interval, 286 processes and
8 logical CPUs: about 200 MB working set and 0.6–0.8% of total CPU (5–6% of one logical
core). Values vary with process count, refresh interval and GPU backend.

## Permissions and limitations

ResTree runs non-elevated and never attempts privilege escalation. Some fields are
unavailable for protected or higher-integrity processes on Windows, and for processes owned
by other users on macOS. Missing fields are shown as `unavailable`; a process with partial
data is marked `partial` in the details panel. For the same reason, killing protected or
other-user processes can fail; the result dialog reports which PIDs failed.

On Windows, *terminate* sends `WM_CLOSE` to the process's main window, or `Ctrl-C` to its
console. `Ctrl-C` is delivered to every process attached to that console, so other processes
sharing it may also receive the signal. *Force kill* uses `TerminateProcess` semantics.

Other MVP limitations:

- Thread and handle counts are not available (`sysinfo` does not expose them portably).
- Per-process GPU memory is Windows-only; macOS shows only the device-level used figure.
  GPU memory of processes owned by other users or of protected processes may be missing on
  Windows.
- All `svchost.exe` processes are grouped as one application; package identity and AUMID
  are not used.
- Zero-value nodes have no rectangle; they remain visible in the details panel.
- The treemap does not animate or preserve layout across snapshots.
- The application is included in its own treemap like any other process.

On first launch the window is shrunk to fit the monitor's logical size when the requested
default would not fit (for example at high display scaling). System fonts are used, so
non-ASCII process names render when the OS provides a suitable font.

## Architecture

Cargo workspace with three crates:

| Crate | Responsibility | Dependencies |
| --- | --- | --- |
| `restree-core` | Data model, metrics, application grouping, process tree, treemap layout and hit testing | std only |
| `restree-collector` | Background sampling thread producing immutable snapshots | `restree-core`, `sysinfo` |
| `restree-app` | eframe/egui user interface | `restree-core`, `restree-collector`, `eframe`, `egui`, `serde` |

The collector and core crates do not depend on egui. The UI never performs blocking process
enumeration; it reads the latest `Arc<ProcessSnapshot>` published by the collector.

Process identity is PID plus start time, so PID reuse does not merge unrelated samples.
The process tree handles missing parents, self-parents and cycles; every process appears at
most once, and `parent value = own value + sum(child subtree values)` holds.

## Testing and CI

`cargo test --workspace` covers identity and CPU normalization, application grouping,
process-tree accounting (roots, orphans, cycles, no double counting), treemap geometry
(containment, sibling non-overlap, area proportionality, zero values, `(self)` nodes) and a
synthetic 1,000-node layout.

GitHub Actions runs formatting, clippy, tests and a release build on `windows-latest` and
`macos-latest`.

## Non-goals and roadmap

Deferred beyond the MVP: compare mode, process termination, private memory metrics,
installers/signing/notarization, layout animation, tray icon, historical charts, and deeper
application identity (package identity, AUMID, bundle id).

## License

MIT. See [LICENSE](LICENSE).
