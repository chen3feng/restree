# Agent Notes

Guidance for agents working in this repository. Keep this file about how to work here,
not about what the code does; the README and `requirements.md` cover that.

## Verify platform APIs empirically before building on them

Do not assume a platform API exists, returns what its name suggests, or is reachable
without privileges. Check it on the target OS first, and check whether the dependency
already exposes it.

Two failures from the GPU memory work (PR #3) make the cost concrete:

1. **Three assumed macOS routes for per-process GPU memory were all closed.**
   `rusage_info_v6` carries physical and neural footprints but no graphics footprint;
   the `task_vm_info` graphics ledger needs a task port, and `task_for_pid` fails with
   `KERN_FAILURE` even for the process's own child without the debug entitlement; the
   IOKit `AGXDeviceUserClient` node exposes per-PID GPU *time*, not bytes. Only
   device-level memory was available. A short C probe against the SDK header and a call
   against a live process would have shown this before any Rust was written.

2. **The hand-written Windows path duplicated the `sysinfo` dependency.**
   `sysinfo 0.40.5` already exposes `Process::gpu_memory()` / `gpu_usage()` on Windows
   with the `gpu` feature on by default, and its macOS backend reads the same IOKit
   `PerformanceStatistics` data. The PDH code that was written by hand was unnecessary.

The cheap version of this check is: grep the dependency source in
`~/.cargo/registry/src/` for the API first, then probe the OS API directly.

## Cross-checking a platform you cannot run

A target that type-checks is not a target that works. On a macOS host, `cargo check
--target x86_64-pc-windows-msvc` proves the code compiles but cannot prove symbols
resolve at link time, that tests pass, or that the values are correct.

- `cargo build --release` for the foreign target, or CI on that OS, is what proves linking.
- Neither proves the *numbers* are right. A runtime comparison against the OS's own
  tool (Task Manager, `ioreg`, `ps`) is a separate check that must be stated or done.

Say plainly in the PR which of these were done and which were not.

## Report unverified things as unverified

Do not let "it compiles" or "the tests pass" stand in for "I saw it work". In PR #3 the
rendered UI was never visually confirmed (no screen-recording permission on the dev
machine, and egui exports no accessibility nodes), so the PR says so explicitly rather
than implying the window was checked.

## Gate order for a merge

CI green on every platform in the matrix, then merge. Do not merge while a matrix job is
still `pending` on the assumption that it will pass — the condition is "green", not
"not red yet". In PR #3 the Windows job was merged past at `pending` and only finished
`success` 22 seconds later; no harm done, but it was the wrong call.

## Commit and merge style

- Conventional Commits: `type(scope): summary`.
- Squash-merge to `main`; the published history is one commit per PR.
- Do not commit `.env`, credentials or large binaries; `/target` is ignored.
