//! Background process sampling for ResTree.
//!
//! The collector owns a `sysinfo::System` on a worker thread and publishes
//! immutable snapshots through an `Arc<Mutex<...>>`. It has no GUI dependency;
//! the UI passes a wake callback (usually `egui::Context::request_repaint`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use restree_core::{ProcessId, ProcessSample, ProcessSnapshot, ProcessStatus};
use sysinfo::{ProcessStatus as SysProcessStatus, System, Users};

/// Called after a new snapshot is published. Must be cheap and thread-safe.
pub type WakeFn = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct SharedState {
    snapshot: Option<Arc<ProcessSnapshot>>,
    generation: u64,
}

/// Handle to the sampling thread.
pub struct Collector {
    shared: Arc<Mutex<SharedState>>,
    interval_ms: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    _thread: JoinHandle<()>,
}

impl Collector {
    pub fn spawn(wake: WakeFn) -> Self {
        let shared = Arc::new(Mutex::new(SharedState::default()));
        let interval_ms = Arc::new(AtomicU64::new(1000));
        let paused = Arc::new(AtomicBool::new(false));

        let thread = {
            let shared = Arc::clone(&shared);
            let interval_ms = Arc::clone(&interval_ms);
            let paused = Arc::clone(&paused);
            thread::Builder::new()
                .name("restree-collector".to_string())
                .spawn(move || run(shared, interval_ms, paused, wake))
                .expect("failed to spawn collector thread")
        };

        Self {
            shared,
            interval_ms,
            paused,
            _thread: thread,
        }
    }

    /// Latest published snapshot, if any.
    pub fn latest(&self) -> Option<Arc<ProcessSnapshot>> {
        self.shared
            .lock()
            .ok()
            .and_then(|state| state.snapshot.clone())
    }

    /// Monotonically increasing snapshot generation.
    pub fn generation(&self) -> u64 {
        self.shared
            .lock()
            .map(|state| state.generation)
            .unwrap_or(0)
    }

    pub fn set_interval_ms(&self, ms: u64) {
        self.interval_ms
            .store(ms.clamp(250, 5000), Ordering::Relaxed);
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }
}

fn run(
    shared: Arc<Mutex<SharedState>>,
    interval_ms: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    wake: WakeFn,
) {
    let mut system = match System::new_all() {
        Ok(system) => system,
        Err(error) => {
            eprintln!("restree: failed to initialize process sampling: {error}");
            return;
        }
    };

    let mut users = Users::new_with_refreshed_list().ok();
    let mut last_users_refresh = Instant::now();

    // sysinfo needs two refreshes before process CPU percentages are meaningful.
    thread::sleep(Duration::from_millis(250));
    system.refresh_all();

    let mut generation = 0u64;
    loop {
        if paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
            continue;
        }

        system.refresh_all();

        if last_users_refresh.elapsed() > Duration::from_secs(60) {
            if let Some(users) = users.as_mut() {
                users.refresh();
            }
            last_users_refresh = Instant::now();
        }

        generation = generation.wrapping_add(1);
        let snapshot = Arc::new(build_snapshot(&system, users.as_ref()));

        if let Ok(mut state) = shared.lock() {
            state.snapshot = Some(snapshot);
            state.generation = generation;
        }

        wake();

        let delay = interval_ms.load(Ordering::Relaxed).clamp(250, 5000);
        thread::sleep(Duration::from_millis(delay));
    }
}

fn build_snapshot(system: &System, users: Option<&Users>) -> ProcessSnapshot {
    let logical_cpus = system.cpus().len().max(1);
    let total_memory = system.total_memory();

    let processes = system
        .processes()
        .values()
        .map(|process| {
            let pid = process.pid().as_u32();
            let exe_path = process.exe().map(|path| path.to_path_buf());
            let cmdline = {
                let parts: Vec<String> = process
                    .cmd()
                    .iter()
                    .map(|part| part.to_string_lossy().into_owned())
                    .collect();
                if parts.is_empty() {
                    None
                } else {
                    Some(parts.join(" "))
                }
            };
            let user = process.user_id().and_then(|uid| {
                users
                    .and_then(|users| users.get_user_by_id(uid))
                    .map(|user| user.name().to_string())
            });
            let accessible = exe_path.is_some() || cmdline.is_some();

            ProcessSample {
                id: ProcessId::new(pid, process.start_time()),
                parent_pid: process.parent().map(|parent| parent.as_u32()),
                name: process.name().to_string_lossy().into_owned(),
                exe_path,
                cmdline,
                user,
                status: map_status(process.status()),
                cpu_per_core: process.cpu_usage(),
                memory_resident: process.memory(),
                memory_virtual: process.virtual_memory(),
                // sysinfo does not expose a portable thread count; deferred.
                thread_count: None,
                accessible,
            }
        })
        .collect();

    ProcessSnapshot {
        taken_at: SystemTime::now(),
        logical_cpus,
        total_memory,
        processes,
    }
}

fn map_status(status: SysProcessStatus) -> ProcessStatus {
    match status {
        SysProcessStatus::Run => ProcessStatus::Running,
        SysProcessStatus::Sleep => ProcessStatus::Sleeping,
        SysProcessStatus::Idle => ProcessStatus::Idle,
        SysProcessStatus::Zombie => ProcessStatus::Zombie,
        SysProcessStatus::Stop => ProcessStatus::Stopped,
        _ => ProcessStatus::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_has_processes_and_sane_totals() {
        let mut system = System::new_all().expect("sysinfo should initialize");
        thread::sleep(Duration::from_millis(200));
        system.refresh_all();

        let snapshot = build_snapshot(&system, None);
        assert!(!snapshot.processes.is_empty());
        assert!(snapshot.logical_cpus >= 1);
        assert!(snapshot.total_memory > 0);
        assert!(snapshot.total_memory_resident() > 0);
    }

    #[test]
    fn interval_is_clamped() {
        let collector = Collector::spawn(Arc::new(|| {}));
        collector.set_interval_ms(1);
        assert_eq!(collector.interval_ms.load(Ordering::Relaxed), 250);
        collector.set_interval_ms(100_000);
        assert_eq!(collector.interval_ms.load(Ordering::Relaxed), 5000);
    }
}
