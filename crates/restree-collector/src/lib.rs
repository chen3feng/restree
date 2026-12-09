//! Background process sampling for ResTree.
//!
//! The collector owns a `sysinfo::System` on a worker thread and publishes
//! immutable snapshots through an `Arc<Mutex<...>>`. It has no GUI dependency;
//! the UI passes a wake callback (usually `egui::Context::request_repaint`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

#[cfg(test)]
use restree_core::MemoryPressure;
use restree_core::{
    io_rate, GpuMemoryInfo, ProcessId, ProcessSample, ProcessSnapshot, ProcessStatus, SwapInfo,
};
use sysinfo::{Pid, ProcessStatus as SysProcessStatus, System, Users};

mod gpu;
mod memory;

pub use gpu::{device_memory, process_memory};
pub use memory::{format_page_in_rate, MemoryReading, MemorySampler};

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
    let mut memory_sampler = MemorySampler::new();
    let mut previous: Option<Arc<ProcessSnapshot>> = None;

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
        let taken_at = Instant::now();
        let memory = memory_sampler.sample(
            taken_at,
            SwapInfo::new(system.used_swap(), system.total_swap()),
        );
        let snapshot = Arc::new(build_snapshot(
            &system,
            users.as_ref(),
            gpu::process_memory(),
            gpu::device_memory(),
            memory,
            previous.as_deref(),
        ));
        previous = Some(Arc::clone(&snapshot));

        if let Ok(mut state) = shared.lock() {
            state.snapshot = Some(snapshot);
            state.generation = generation;
        }

        wake();

        let delay = interval_ms.load(Ordering::Relaxed).clamp(250, 5000);
        thread::sleep(Duration::from_millis(delay));
    }
}

fn build_snapshot(
    system: &System,
    users: Option<&Users>,
    gpu_per_process: HashMap<u32, u64>,
    gpu_device: Option<GpuMemoryInfo>,
    memory: MemoryReading,
    previous: Option<&ProcessSnapshot>,
) -> ProcessSnapshot {
    let taken_at = SystemTime::now();
    let elapsed = previous.and_then(|previous| taken_at.duration_since(previous.taken_at).ok());
    let previous_ids: HashSet<ProcessId> = previous
        .map(|previous| {
            previous
                .processes
                .iter()
                .map(|process| process.id)
                .collect()
        })
        .unwrap_or_default();
    let logical_cpus = system.cpus().len().max(1);
    let total_memory = system.total_memory();
    let has_gpu_per_process = !gpu_per_process.is_empty();

    let processes = system
        .processes()
        .values()
        .map(|process| {
            let id = ProcessId::new(process.pid().as_u32(), process.start_time());
            let pid = id.pid;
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
            // When the platform reports GPU memory at all, a process absent from
            // the map has no GPU allocation, which is a real zero. Where the
            // platform reports nothing, the field stays unknown instead.
            let memory_gpu =
                has_gpu_per_process.then(|| gpu_per_process.get(&pid).copied().unwrap_or(0));
            // sysinfo reports disk bytes since the last refresh. Dividing by the
            // real interval turns the delta into a rate; a process absent from
            // the previous snapshot has no comparable delta (its first report is
            // its lifetime total), so its rate stays unknown for one sample.
            let disk_bytes_per_sec = if previous_ids.contains(&id) {
                elapsed.and_then(|elapsed| {
                    let usage = process.disk_usage();
                    io_rate(
                        usage.read_bytes.saturating_add(usage.written_bytes),
                        elapsed,
                    )
                })
            } else {
                None
            };

            ProcessSample {
                id,
                parent_pid: process.parent().map(|parent| parent.as_u32()),
                name: process.name().to_string_lossy().into_owned(),
                exe_path,
                cmdline,
                user,
                status: map_status(process.status()),
                cpu_per_core: process.cpu_usage(),
                memory_resident: process.memory(),
                memory_virtual: process.virtual_memory(),
                memory_gpu,
                disk_bytes_per_sec,
                // sysinfo does not expose a portable thread count; deferred.
                thread_count: None,
                accessible,
            }
        })
        .collect();

    ProcessSnapshot {
        taken_at,
        logical_cpus,
        total_memory,
        gpu_memory: gpu_device,
        memory_pressure: memory.pressure,
        swap: memory.swap,
        page_ins_per_sec: memory.page_ins_per_sec,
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

/// How a kill request should be delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillMode {
    /// Ask the process to exit: SIGTERM on Unix, WM_CLOSE or Ctrl-C on Windows.
    Graceful,
    /// Terminate immediately: SIGKILL on Unix, TerminateProcess on Windows.
    Force,
}

#[derive(Clone, Debug)]
pub struct KillFailure {
    pub id: ProcessId,
    pub error: String,
}

#[derive(Clone, Debug)]
pub struct KillReport {
    pub mode: KillMode,
    pub requested: usize,
    pub succeeded: usize,
    pub failures: Vec<KillFailure>,
}

impl KillReport {
    pub fn all_succeeded(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Kill the given processes after verifying that each PID still belongs to the
/// sampled process (PID plus start time), so a reused PID is never killed.
pub fn kill_processes(targets: &[ProcessId], mode: KillMode) -> KillReport {
    let mut report = KillReport {
        mode,
        requested: targets.len(),
        succeeded: 0,
        failures: Vec::new(),
    };

    let system = match System::new_all() {
        Ok(system) => system,
        Err(error) => {
            let message = format!("failed to initialize process sampling: {error}");
            report.failures = targets
                .iter()
                .map(|id| KillFailure {
                    id: *id,
                    error: message.clone(),
                })
                .collect();
            return report;
        }
    };

    for id in targets {
        match kill_one(&system, *id, mode) {
            Ok(()) => report.succeeded += 1,
            Err(error) => report.failures.push(KillFailure { id: *id, error }),
        }
    }
    report
}

fn kill_one(system: &System, id: ProcessId, mode: KillMode) -> Result<(), String> {
    let process = system
        .process(Pid::from_u32(id.pid))
        .ok_or_else(|| "process has already exited".to_string())?;
    if process.start_time() != id.start_time {
        return Err("PID was reused by another process; refusing to kill".to_string());
    }

    match mode {
        KillMode::Force => force_kill(process, id.pid),
        KillMode::Graceful => graceful_kill(process, id.pid),
    }
}

#[cfg(windows)]
fn force_kill(_process: &sysinfo::Process, pid: u32) -> Result<(), String> {
    windows_kill::terminate_force(pid)
}

#[cfg(not(windows))]
fn force_kill(process: &sysinfo::Process, _pid: u32) -> Result<(), String> {
    if process.kill() {
        Ok(())
    } else {
        Err("kill failed (insufficient permissions?)".to_string())
    }
}

#[cfg(unix)]
fn graceful_kill(process: &sysinfo::Process, _pid: u32) -> Result<(), String> {
    match process.kill_with(sysinfo::Signal::Term) {
        Some(true) => Ok(()),
        Some(false) => Err("failed to send SIGTERM (insufficient permissions?)".to_string()),
        None => Err("SIGTERM is not supported on this platform".to_string()),
    }
}

#[cfg(windows)]
fn graceful_kill(_process: &sysinfo::Process, pid: u32) -> Result<(), String> {
    windows_kill::terminate(pid)
}

#[cfg(not(any(unix, windows)))]
fn graceful_kill(_process: &sysinfo::Process, _pid: u32) -> Result<(), String> {
    Err("graceful termination is not supported on this platform".to_string())
}

#[cfg(windows)]
mod windows_kill {
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows_sys::Win32::System::Console::{
        AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler, CTRL_C_EVENT,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowThreadProcessId,
        IsWindowVisible, PostMessageW, GWL_EXSTYLE, GW_OWNER, WM_CLOSE, WS_EX_TOOLWINDOW,
    };

    struct WindowSearch {
        pid: u32,
        found: HWND,
    }

    unsafe extern "system" fn find_main_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = &mut *(lparam as *mut WindowSearch);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != search.pid
            || IsWindowVisible(hwnd) == 0
            || !GetWindow(hwnd, GW_OWNER).is_null()
            || (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW) != 0
            || GetWindowTextLengthW(hwnd) == 0
        {
            return 1;
        }
        search.found = hwnd;
        0
    }

    fn main_window(pid: u32) -> Option<HWND> {
        let mut search = WindowSearch {
            pid,
            found: std::ptr::null_mut(),
        };
        unsafe {
            EnumWindows(
                Some(find_main_window),
                &mut search as *mut WindowSearch as LPARAM,
            );
        }
        if search.found.is_null() {
            None
        } else {
            Some(search.found)
        }
    }

    /// Ask a GUI app to close via WM_CLOSE, or send Ctrl-C to a console app.
    ///
    /// Ctrl-C is delivered to every process attached to the target's console,
    /// because Windows cannot target CTRL_C_EVENT at a single process group.
    pub fn terminate(pid: u32) -> Result<(), String> {
        if let Some(hwnd) = main_window(pid) {
            if unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) } != 0 {
                return Ok(());
            }
        }

        // No usable window: attach to the target's console and send Ctrl-C.
        unsafe {
            if AttachConsole(pid) == 0 {
                // We may already be attached to a console; detach and retry.
                FreeConsole();
                if AttachConsole(pid) == 0 {
                    return Err("no main window or console found; use Force kill".to_string());
                }
            }
            // Ignore the Ctrl-C we are about to broadcast, then restore the handler.
            SetConsoleCtrlHandler(None, 1);
            let sent = GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) != 0;
            SetConsoleCtrlHandler(None, 0);
            FreeConsole();
            if sent {
                Ok(())
            } else {
                Err("failed to send Ctrl-C to the process console".to_string())
            }
        }
    }

    /// Terminate immediately via `TerminateProcess`, without a console or window.
    pub fn terminate_force(pid: u32) -> Result<(), String> {
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if handle.is_null() {
                return Err("OpenProcess failed (insufficient permissions?)".to_string());
            }
            let terminated = TerminateProcess(handle, 1) != 0;
            CloseHandle(handle);
            if terminated {
                Ok(())
            } else {
                Err("TerminateProcess failed".to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_memory() -> MemoryReading {
        MemoryReading::default()
    }

    #[test]
    fn snapshot_has_processes_and_sane_totals() {
        let mut system = System::new_all().expect("sysinfo should initialize");
        thread::sleep(Duration::from_millis(200));
        system.refresh_all();

        let snapshot = build_snapshot(&system, None, HashMap::new(), None, no_memory(), None);
        assert!(!snapshot.processes.is_empty());
        assert!(snapshot.logical_cpus >= 1);
        assert!(snapshot.total_memory > 0);
        assert!(snapshot.total_memory_resident() > 0);
    }

    #[test]
    fn the_first_snapshot_reports_no_disk_rate() {
        let mut system = System::new_all().expect("sysinfo should initialize");
        thread::sleep(Duration::from_millis(200));
        system.refresh_all();

        let snapshot = build_snapshot(&system, None, HashMap::new(), None, no_memory(), None);

        assert!(snapshot
            .processes
            .iter()
            .all(|process| process.disk_bytes_per_sec.is_none()));
    }

    #[test]
    fn a_second_snapshot_measures_disk_rate_for_seen_processes() {
        let mut system = System::new_all().expect("sysinfo should initialize");
        thread::sleep(Duration::from_millis(200));
        system.refresh_all();
        let first = build_snapshot(&system, None, HashMap::new(), None, no_memory(), None);

        thread::sleep(Duration::from_millis(100));
        system.refresh_all();
        let second = build_snapshot(
            &system,
            None,
            HashMap::new(),
            None,
            no_memory(),
            Some(&first),
        );

        let seen: HashSet<ProcessId> = first.processes.iter().map(|process| process.id).collect();
        for process in &second.processes {
            if seen.contains(&process.id) {
                let rate = process.disk_bytes_per_sec.unwrap_or_else(|| {
                    panic!("pid {} was seen before but has no rate", process.id.pid)
                });
                assert!(
                    rate.is_finite() && rate >= 0.0,
                    "pid {} reported an invalid rate {rate}",
                    process.id.pid
                );
            } else {
                assert!(
                    process.disk_bytes_per_sec.is_none(),
                    "a newly seen process must not report its lifetime total as a rate"
                );
            }
        }
    }

    #[test]
    fn gpu_memory_is_unknown_when_the_platform_reports_nothing() {
        let mut system = System::new_all().expect("sysinfo should initialize");
        thread::sleep(Duration::from_millis(200));
        system.refresh_all();

        let snapshot = build_snapshot(&system, None, HashMap::new(), None, no_memory(), None);

        // No per-process map means "unknown", never a fabricated zero.
        assert!(snapshot.processes.iter().all(|p| p.memory_gpu.is_none()));
        assert_eq!(snapshot.total_memory_gpu(), None);
        assert!(snapshot.gpu_memory.is_none());
    }

    #[test]
    fn gpu_memory_map_is_joined_by_pid_and_filled_with_zero() {
        let mut system = System::new_all().expect("sysinfo should initialize");
        thread::sleep(Duration::from_millis(200));
        system.refresh_all();

        let Some((pid, _)) = system.processes().iter().next().map(|(pid, _)| (*pid, ())) else {
            return;
        };
        let pid = pid.as_u32();
        let mut map = HashMap::new();
        map.insert(pid, 7 * 1024 * 1024);

        let device = GpuMemoryInfo {
            used: 100,
            total: None,
        };
        let snapshot = build_snapshot(&system, None, map, Some(device), no_memory(), None);

        let sampled = snapshot.by_pid(pid).expect("sampled pid should be present");
        assert_eq!(sampled.memory_gpu, Some(7 * 1024 * 1024));
        assert_eq!(sampled.memory_gpu, Some(7 * 1024 * 1024));
        // Every other process has no GPU allocation: zero, not unknown.
        assert!(snapshot
            .processes
            .iter()
            .filter(|p| p.id.pid != pid)
            .all(|p| p.memory_gpu == Some(0)));
        assert_eq!(snapshot.total_memory_gpu(), Some(7 * 1024 * 1024));
        assert_eq!(snapshot.gpu_memory, Some(device));
    }

    #[test]
    fn memory_reading_reaches_the_snapshot_unchanged() {
        // The machine-wide figures are copied through, not recomputed, so a
        // wrong field assignment shows up here.
        let system = System::new_all().expect("sysinfo should initialize");
        let reading = MemoryReading {
            pressure: Some(MemoryPressure::Critical),
            swap: Some(SwapInfo {
                used: 900,
                total: 1000,
            }),
            page_ins_per_sec: Some(1234.5),
        };

        let snapshot = build_snapshot(&system, None, HashMap::new(), None, reading, None);

        assert_eq!(snapshot.memory_pressure, Some(MemoryPressure::Critical));
        assert_eq!(
            snapshot.swap,
            Some(SwapInfo {
                used: 900,
                total: 1000
            })
        );
        assert_eq!(snapshot.page_ins_per_sec, Some(1234.5));
    }

    #[test]
    fn interval_is_clamped() {
        let collector = Collector::spawn(Arc::new(|| {}));
        collector.set_interval_ms(1);
        assert_eq!(collector.interval_ms.load(Ordering::Relaxed), 250);
        collector.set_interval_ms(100_000);
        assert_eq!(collector.interval_ms.load(Ordering::Relaxed), 5000);
    }

    #[test]
    fn kill_refuses_a_reused_pid() {
        let system = System::new_all().expect("sysinfo should initialize");
        let pid = std::process::id();
        let Some(process) = system.process(Pid::from_u32(pid)) else {
            return;
        };
        let wrong_identity = ProcessId::new(pid, process.start_time().wrapping_add(1));

        let report = kill_processes(&[wrong_identity], KillMode::Force);

        assert_eq!(report.succeeded, 0);
        assert_eq!(report.failures.len(), 1);
        assert!(report.failures[0].error.contains("reused"));
    }

    #[cfg(unix)]
    fn spawn_sleep() -> (std::process::Child, ProcessId) {
        let child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        let mut system = System::new_all().expect("sysinfo should initialize");

        let deadline = Instant::now() + Duration::from_secs(2);
        let start_time = loop {
            if let Some(process) = system.process(Pid::from_u32(pid)) {
                break process.start_time();
            }
            assert!(
                Instant::now() < deadline,
                "spawned process not visible to sysinfo"
            );
            thread::sleep(Duration::from_millis(20));
            system.refresh_all();
        };
        (child, ProcessId::new(pid, start_time))
    }

    #[cfg(unix)]
    #[test]
    fn graceful_kill_terminates_spawned_process() {
        let (mut child, id) = spawn_sleep();
        let report = kill_processes(&[id], KillMode::Graceful);
        assert_eq!(report.succeeded, 1, "failures: {:?}", report.failures);
        assert!(!child.wait().expect("wait for child").success());
    }

    #[cfg(unix)]
    #[test]
    fn force_kill_terminates_spawned_process() {
        let (mut child, id) = spawn_sleep();
        let report = kill_processes(&[id], KillMode::Force);
        assert_eq!(report.succeeded, 1, "failures: {:?}", report.failures);
        assert!(!child.wait().expect("wait for child").success());
    }
}
