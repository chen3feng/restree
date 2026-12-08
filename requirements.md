# ResTree

## Real-time Process Resource Treemap — MVP Specification

Version: 0.1 (MVP)
Status: Approved for implementation
Date: 2026-12-06

This document supersedes the earlier "WinTree" draft. It keeps the product intent and
the correct technical requirements, and narrows the deliverable to an implementable MVP.
Deferred items are listed explicitly in §3.

---

# 1. Product Summary

ResTree is a cross-platform desktop application that visualizes system-wide process
resource consumption as a live treemap, inspired by WinDirStat.

It provides two independent organization models over the same process snapshot:

1. **Application View** — processes grouped by application.
2. **Process Tree View** — the actual parent/child process hierarchy.

Both views support memory, CPU and (on Windows) per-process GPU memory visualization.
The treemap is the primary user interface; tables and panels are supplementary.

Goals:

- Which applications consume the most memory?
- Which processes consume the most CPU?
- Which child processes contribute most to an application's usage?
- How are resources distributed across the system?
- How does usage change over time?

Non-goals: a conventional task manager, long-term history, remote monitoring,
per-thread analysis.

---

# 2. Decisions

| Topic | Decision |
|---|---|
| Name | ResTree |
| Language | Rust (stable, 1.99+) |
| UI | egui / eframe |
| Process data | `sysinfo` crate (native OS APIs underneath) |
| Platforms | Windows 10/11 x64; macOS 13+ (arm64 primary, x86_64 best effort) |
| macOS validation | GitHub Actions `macos-latest` |
| v1 scope | MVP, see §3 |
| Application grouping | Normalized executable path + known-name rules + Uncategorized |
| Memory metric | Working Set (Windows) / Resident (macOS), explicitly labeled |
| Elevation | Non-elevated by default; incomplete data is marked; no auto-elevation |
| Layout | Squarified, stable ordering; re-layout per snapshot; no animation |
| Packaging | Portable binaries; no installer, signing or notarization |
| CI | GitHub Actions, `windows-latest` + `macos-latest` |

---

# 3. MVP Scope

## 3.1 In scope

- Live process sampling on Windows and macOS.
- Application View and Process Tree View over one shared snapshot.
- Memory treemap (resident / working set).
- CPU treemap, per-core and normalized modes.
- Squarified nested layout, hit testing, tooltips, labels.
- Selection, drill-down, breadcrumb navigation, hover highlighting.
- Search by name and PID.
- Details panel.
- Dark and light themes.
- Configurable refresh interval and pause.
- Settings persistence.
- Unit tests for core logic and treemap geometry.
- CI on Windows and macOS.

## 3.2 Deferred (post-MVP)

- Compare mode (side-by-side CPU and memory).
- Process termination.
- Private Working Set, Private Bytes, Physical Footprint.
- Installers, code signing, notarization, auto-update.
- Layout animation and freeze-layout.
- Tray icon, always-on-top, screenshot export.
- Localization and a formal accessibility audit.
- Historical charts and long-term history.
- Application identity beyond executable path (package identity, AUMID, bundle id
  beyond the `.app` path heuristic).

---

# 4. Architecture

Cargo workspace with three crates:

| Crate | Responsibility | Dependencies |
|---|---|---|
| `restree-core` | Platform-independent data model, metrics, aggregation, process tree, treemap layout and hit testing | None (std only) |
| `restree-collector` | Background sampling thread built on `sysinfo`; produces immutable snapshots | `restree-core`, `sysinfo` |
| `restree-app` | eframe/egui user interface | `restree-core`, `restree-collector`, `eframe`, `egui`, `serde` |

Data flow:

```text
collector thread (sysinfo)
        |
        v
Arc<ProcessSnapshot> + generation   (shared, mutex-protected)
        |
        v
UI reads latest snapshot
        |
        +--> Application model (group by executable)
        |
        +--> Process tree model (parent/child)
        |
        v
Treemap layout (squarified, flat or nested)
        |
        v
egui rendering, hit testing, details
```

The collector and core crates must not depend on egui. The UI must not perform
blocking process enumeration.

---

# 5. Data Collection

## 5.1 Fields

| Field | MVP availability | Notes |
|---|---|---|
| PID | Yes | |
| PPID | Yes | Parent PID, may be missing |
| Process name | Yes | |
| Executable path | Best effort | May be unavailable for protected processes |
| Command line | Best effort | May be unavailable; not required for MVP correctness |
| Start time | Yes | Used for identity |
| CPU per-core | Yes | Percent of one logical CPU; may exceed 100% |
| CPU normalized | Derived | Per-core / logical CPU count |
| Resident memory | Yes | Working Set on Windows, Resident on macOS |
| GPU memory | Windows only | Dedicated + shared usage per process; macOS exposes no per-process figure |
| Virtual memory | Yes | macOS: virtual address size. Windows: private commit / pagefile charge, labeled "Commit (pagefile)" |
| Memory pressure | macOS graded; Windows boolean | macOS Normal/Warning/Critical; Windows low-memory only, shown as Warning |
| Swap | Yes | macOS swap file; Windows commit beyond physical RAM |
| Page-in rate | Yes | macOS derived from a lifetime counter over real elapsed time; Windows PDH Pages Input/sec |
| User account | Best effort | May be unavailable |
| Process status | Yes | |
| Thread count | Not available in MVP | `sysinfo` does not expose it portably |
| Handle count | Not available in MVP | Windows-only; deferred |
| Private / footprint | Not available in MVP | Deferred |

Missing data must be shown as "unavailable", never silently substituted.

## 5.2 Process identity

Identity is **PID + process start time**. PID alone is insufficient because operating
systems reuse PIDs. If start time is unavailable, the sample is marked unverified and
must not inherit metrics across sampling cycles.

## 5.3 Sampling

- Background thread, default interval 1000 ms, configurable 250–5000 ms.
- First refresh is a warm-up; CPU values become meaningful after the second refresh.
- Processes appearing and disappearing between samples are handled naturally.
- The UI reads an immutable snapshot; no enumeration on the UI thread.
- Pause stops sampling without stopping the UI.

## 5.4 CPU calculation

`sysinfo` reports process CPU relative to one logical CPU. ResTree exposes:

1. **Per-core equivalent**: 100% = one fully used logical CPU; values may exceed 100%.
2. **Normalized**: per-core value / logical CPU count; 100% = all CPUs.

The selected mode is always visible in the UI. CPU percentages use the elapsed time
between refreshes, not the nominal interval.

## 5.5 Permissions

The application runs non-elevated by default. Inaccessible fields are omitted and the
UI marks the process as partially visible. Auto-elevation and privilege escalation are
out of scope for MVP.

Known limitations to document:

- Windows: executable path, command line and memory may be unavailable for protected
  or higher-integrity processes.
- macOS: some fields are restricted for processes owned by other users.

---

# 6. Memory Semantics

- Windows metric: **Working Set** (resident).
- macOS metric: **Resident Memory**.
- These are not interchangeable with private bytes, private working set or physical
  footprint; those metrics are deferred.
- The treemap root denominator is the **sum of represented process values**, not total
  physical RAM.
- Shared pages may be counted in more than one process. The UI must state that the
  treemap shows "share of represented process memory", not exclusive physical usage.
- The status bar may show total physical RAM separately, clearly labeled.
- Memory pressure, swap and page-in rate are additional status-bar signals. They must not
  replace or blend into the resident-memory metric: swap and resident are different
  quantities and reporting them in one treemap would be misleading.
- The first sample reports no page-in rate, because there is no previous sample to
  measure against. It must not be shown as 0.

---

# 7. Views

Both views use the same `ProcessSnapshot`.

## 7.1 Application View

- Group key: normalized executable path. On macOS, a process inside an `.app` bundle
  is grouped by the outermost `.app` bundle path.
- Display name: known-name table where available, otherwise the executable stem.
- Processes without an executable path go to **Uncategorized**.
- The root treemap shows one rectangle per application, area proportional to the
  aggregate value.
- Clicking an application selects it and lists its processes in the details panel.
- Double-clicking drills into the application: the treemap then shows its processes;
  the breadcrumb returns to the application list.
- MVP limitation: all `svchost.exe` processes are grouped as one application; package
  identity and AUMID are not used.

## 7.2 Process Tree View

- Parent/child relationships come from PPID.
- Processes with no parent (or parent PID 0) are roots.
- Processes whose parent PID is missing are grouped under **Orphans**.
- Cycles are broken defensively; nodes unreachable from a root are placed under
  Orphans as leaves so their value is not lost.
- The treemap is nested: a parent rectangle represents its whole subtree.
- The parent's own resource is shown as a pseudo-child labeled **(self)**.
- Invariant: `parent value = parent own value + sum(child subtree values)`.
- Each process appears exactly once; no double counting.
- Interactions: select, drill-down, breadcrumb, hover, search, details.

---

# 8. Treemap Engine

## 8.1 Layout

- Squarified treemap (Bruls et al.) for approximately square rectangles.
- Sibling order: value descending, then stable key ascending.
- Flat mode: Application View lays out the current root's direct children only.
- Nested mode: Process Tree View lays out the full subtree.
- A process node with children contributes an extra **(self)** entry for its own value.
- Area = `value / sum(sibling values) * parent area`.
- Zero or negative values receive no rectangle; they remain visible in the details panel.
- No minimum-area distortion in MVP. Tiny rectangles are still hoverable; a
  supplementary list is deferred.
- Floating-point geometry is clamped to the parent rectangle.

## 8.2 Hit testing

The deepest rectangle containing the pointer wins. Self pseudo-nodes resolve to their
owning process for details and selection.

## 8.3 Rendering

- Distinct color per application key, consistent across views.
- 1 px borders; labels only where they fit.
- Container labels are drawn as a small overlay badge.
- Hover: outline plus tooltip with name, PID, PPID, CPU, memory, percentage of the
  represented total, and executable path.
- Selection: persistent outline.
- Search: matching nodes are highlighted; non-matching nodes are dimmed.
- 1,000+ nodes must remain interactive.

---

# 9. User Interface

```text
+--------------------------------------------------------------------------+
| ResTree   [Applications] [Process Tree]   [Memory v]  [Search...]  [Pause]|
+--------------------------------------------------------------------------+
| All Applications > Chrome          Refresh [1.0 s]   Processes: 312       |
+-------------------------------------------------------------+------------+
|                                                             |            |
|                      MAIN TREEMAP                           |  DETAILS   |
|                                                             |            |
+-------------------------------------------------------------+------------+
| Resident 12.3 GB / 32.0 GB RAM | CPU 23.4% | 1 logical CPUs | updated ... |
+--------------------------------------------------------------------------+
```

Requirements:

- Dark and light themes.
- High-DPI support (egui default).
- Responsive resizing.
- Tooltips, details panel, search.
- Configurable refresh interval, pause.
- Metric selector: Resident Memory, CPU (per-core), CPU (normalized).
- Info window documenting metric semantics and limitations.
- Best-effort CJK font loading so non-ASCII process names render.
- Settings persisted: view, metric, theme, interval, per-view navigation state.

---

# 10. Performance

| Requirement | Target |
|---|---|
| Process count | At least 1,000 nodes |
| Default interval | 1 second |
| UI thread | Never blocked by enumeration |
| Model/layout rebuild | Only when snapshot, view, metric, navigation or size changes |
| Own overhead | Measured and reported in the README |

`sysinfo` sampling runs on a worker thread. The UI clones only `Arc` snapshots.

---

# 11. Reliability

- Never panic because one process is inaccessible.
- Handle missing fields with `Option`.
- PID reuse handled by start-time identity.
- Orphans and cycles handled.
- Zero totals handled without division by zero.
- A selected process that disappears is shown as ended; the UI does not crash.
- Geometry is clamped; no NaN or negative dimensions.

---

# 12. Testing

## 12.1 Unit tests

- Process identity and start-time handling.
- CPU normalization.
- Application grouping by path, known names, macOS bundle path, Uncategorized.
- Process tree: roots, orphans, cycles, no double counting.
- Treemap: containment, sibling non-overlap, area proportionality, zero values,
  self pseudo-node, nested invariants.
- Synthetic 1,000-node tree layout.

## 12.2 Integration

- Collector smoke test on each platform (process count > 0, sane totals).
- CI runs build, tests and clippy on Windows and macOS.

---

# 13. Build, CI and Distribution

- `cargo build --release`.
- `cargo test --workspace`.
- GitHub Actions matrix: `windows-latest`, `macos-latest`.
- MVP distributes portable binaries. Installers, signing and notarization are deferred.
- macOS `.app` bundling is deferred; the binary is run from `cargo` or copied manually.
- README documents build, run, permissions and metric limitations.

---

# 14. Roadmap

| Phase | Deliverable |
|---|---|
| 0 | Workspace scaffold, core model and metrics |
| 1 | `sysinfo` collector and snapshot pipeline |
| 2 | Application grouping and process tree |
| 3 | Squarified treemap and geometry tests |
| 4 | eframe UI: views, metrics, treemap, details |
| 5 | Search, breadcrumbs, settings, themes |
| 6 | Tests, CI, README, Windows verification |

Post-MVP: Compare mode, private metrics, termination, packaging, animation.

---

# 15. Acceptance Criteria

## Core

- [ ] Both views work over the same snapshot.
- [ ] Memory and CPU treemaps work.
- [ ] Treemap areas represent resource proportions.
- [ ] Nested parent/child geometry is correct.
- [ ] Parent value equals own value plus child subtrees.
- [ ] No resource double counting.
- [ ] Zero-value nodes do not cause division by zero.

## Interaction

- [ ] Application and process selection work.
- [ ] Drill-down and breadcrumb navigation work.
- [ ] Search by name and PID works.
- [ ] Tooltips and details panel work.
- [ ] Hover and selection highlighting work.

## Cross-platform

- [ ] Windows build and tests pass.
- [ ] macOS build and tests pass in CI.
- [ ] Metric names and semantics are labeled per platform.

## Quality

- [ ] Unit tests pass.
- [ ] 1,000 synthetic nodes lay out correctly.
- [ ] UI stays responsive while sampling.
- [ ] README documents build, run and limitations.
- [ ] No panic on inaccessible processes.

---

# 16. Instructions to the Implementing Agent

- Implement incrementally; compile and test after each phase.
- Do not claim functionality is complete until it has been built and tested.
- Keep `restree-core` free of platform and GUI dependencies.
- Record outstanding limitations in the README and in the info window.
- Prefer correctness of accounting and geometry over visual polish.
- Never silently substitute one metric for another.
