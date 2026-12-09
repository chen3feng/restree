use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// Stable process identity.
///
/// A PID alone is not enough because operating systems reuse PIDs. The pair of
/// PID and process start time survives PID reuse and keeps selections stable
/// across sampling cycles.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct ProcessId {
    pub pid: u32,
    pub start_time: u64,
}

impl ProcessId {
    pub const fn new(pid: u32, start_time: u64) -> Self {
        Self { pid, start_time }
    }

    /// Stable string key used by the models and the UI.
    pub fn key(&self) -> String {
        format!("p:{}:{}", self.pid, self.start_time)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProcessStatus {
    Running,
    Sleeping,
    Idle,
    Zombie,
    Stopped,
    Unknown,
}

/// One process in one sampling cycle.
#[derive(Clone, Debug)]
pub struct ProcessSample {
    pub id: ProcessId,
    pub parent_pid: Option<u32>,
    pub name: String,
    pub exe_path: Option<PathBuf>,
    pub cmdline: Option<String>,
    pub user: Option<String>,
    pub status: ProcessStatus,
    /// Percent of one logical CPU. May exceed 100.
    pub cpu_per_core: f32,
    /// Resident / working-set bytes.
    pub memory_resident: u64,
    /// `sysinfo`'s virtual memory figure. Its meaning differs by platform:
    /// macOS reports the task's virtual address size, Windows reports
    /// `PROCESS_MEMORY_COUNTERS_EX.PrivateUsage`, which Microsoft documents as
    /// the process's pagefile / commit charge (Task Manager's "Commit size").
    /// Windows has no virtual-address-space figure through this API, and macOS
    /// has no per-process pagefile figure, so the two platforms answer
    /// different questions with one field. [`memory_virtual_label`] names it.
    pub memory_virtual: u64,
    /// Bytes of GPU memory the process has allocated.
    ///
    /// `None` means the platform (or this process) does not expose a per-process
    /// GPU memory figure; it is never silently reported as zero. Only Windows
    /// provides it today (PDH `GPU Process Memory`, dedicated + shared).
    pub memory_gpu: Option<u64>,
    /// Bytes read and written per second, measured between the previous sample
    /// and this one.
    ///
    /// `None` when there is no previous sample to compare against: the first
    /// snapshot, or a process seen for the first time. A real zero is `Some(0.0)`.
    pub disk_bytes_per_sec: Option<f64>,
    pub thread_count: Option<u32>,
    /// Whether the platform exposed the basic identifying fields.
    pub accessible: bool,
}

impl ProcessSample {
    /// Normalized CPU: percent of all logical CPUs combined.
    pub fn cpu_normalized(&self, logical_cpus: usize) -> f32 {
        if logical_cpus == 0 {
            0.0
        } else {
            self.cpu_per_core / logical_cpus as f32
        }
    }
}

/// Label for [`ProcessSample::memory_virtual`], because the two platforms
/// report different quantities in that field.
pub fn memory_virtual_label() -> &'static str {
    if cfg!(windows) {
        "Commit (pagefile)"
    } else {
        "Virtual"
    }
}

/// Machine-wide memory pressure, as the operating system reports it.
///
/// Both platforms do not grade pressure the same way: macOS reports normal,
/// warning and critical; Windows exposes only a boolean low-memory condition,
/// which is reported as [`MemoryPressure::Warning`] here because that is the
/// strength of the claim the OS actually makes. `Critical` is macOS-only.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemoryPressure {
    Normal,
    Warning,
    Critical,
}

impl MemoryPressure {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Warning => "Warning",
            Self::Critical => "Critical",
        }
    }
}

/// Swap in use on the machine.
///
/// The platforms do not mean the same thing: macOS reports the swap file
/// (`vm.swapusage`), Windows reports commit charge beyond physical RAM
/// (`CommitTotal - PhysicalTotal`). Both answer "how much has been pushed out
/// of RAM", which is what the status bar is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapInfo {
    pub used: u64,
    pub total: u64,
}

impl SwapInfo {
    /// Build from raw OS figures, or `None` when no swap is configured.
    ///
    /// `used` is clamped to `total`: the two figures are read in separate
    /// syscalls, so a resize between them can otherwise produce `used > total`.
    pub fn new(used: u64, total: u64) -> Option<Self> {
        (total > 0).then(|| Self {
            used: used.min(total),
            total,
        })
    }
}

/// Device-level GPU memory, when the platform exposes it.
///
/// This is a machine-wide figure and is never split across processes; the
/// per-process view uses [`ProcessSample::memory_gpu`] instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuMemoryInfo {
    /// GPU memory currently in use.
    pub used: u64,
    /// Installed / budget GPU memory, when the platform reports it.
    pub total: Option<u64>,
}

/// Immutable result of one sampling cycle.
#[derive(Clone, Debug)]
pub struct ProcessSnapshot {
    pub taken_at: SystemTime,
    pub logical_cpus: usize,
    pub total_memory: u64,
    /// Device-level GPU memory, `None` where the platform does not report it.
    pub gpu_memory: Option<GpuMemoryInfo>,
    /// Current memory pressure, `None` where the platform reports nothing.
    pub memory_pressure: Option<MemoryPressure>,
    /// Swap in use, `None` when there is no swap space or the platform does
    /// not report it (a machine with swap disabled is not "0 of 0").
    pub swap: Option<SwapInfo>,
    /// Page-ins per second since the previous sample.
    ///
    /// The first sample has no previous one to measure against and reports
    /// `None` rather than a fabricated rate.
    pub page_ins_per_sec: Option<f64>,
    pub processes: Vec<ProcessSample>,
}

impl ProcessSnapshot {
    pub fn process_count(&self) -> usize {
        self.processes.len()
    }

    pub fn total_memory_resident(&self) -> u64 {
        self.processes.iter().map(|p| p.memory_resident).sum()
    }

    /// Sum of the represented per-process GPU memory.
    ///
    /// Processes whose GPU memory is unknown contribute nothing, so this is the
    /// sum of *known* values. Returns `None` when no process reports one.
    pub fn total_memory_gpu(&self) -> Option<u64> {
        self.processes
            .iter()
            .filter_map(|p| p.memory_gpu)
            .reduce(|acc, value| acc.saturating_add(value))
    }

    pub fn total_cpu_per_core(&self) -> f32 {
        self.processes.iter().map(|p| p.cpu_per_core).sum()
    }

    pub fn total_cpu_normalized(&self) -> f32 {
        self.processes
            .iter()
            .map(|p| p.cpu_normalized(self.logical_cpus))
            .sum()
    }

    pub fn by_pid(&self, pid: u32) -> Option<&ProcessSample> {
        self.processes.iter().find(|p| p.id.pid == pid)
    }
}

/// Page-in rate from two cumulative counters and the elapsed interval.
///
/// `None` when either counter is missing, when the interval is not positive,
/// or when the counter went backwards (a counter reset must not be reported as
/// a huge negative rate). macOS exposes page-ins only as a lifetime count, so
/// the difference over real elapsed time is the only honest way to get a rate
/// there; Windows computes the rate itself and does not call this.
pub fn page_in_rate(previous: Option<u64>, current: Option<u64>, elapsed: Duration) -> Option<f64> {
    let (previous, current) = (previous?, current?);
    let seconds = elapsed.as_secs_f64();
    if seconds <= 0.0 || !seconds.is_finite() {
        return None;
    }
    let delta = current.checked_sub(previous)?;
    Some(delta as f64 / seconds)
}

/// Byte-rate from a byte delta over the real elapsed interval.
///
/// `None` when the interval is not positive; a zero delta is a real zero rate.
pub fn io_rate(delta_bytes: u64, elapsed: Duration) -> Option<f64> {
    let seconds = elapsed.as_secs_f64();
    if seconds <= 0.0 || !seconds.is_finite() {
        return None;
    }
    Some(delta_bytes as f64 / seconds)
}

/// Test helper: build a sample with a deterministic start time.
#[cfg(test)]
pub fn sample(
    pid: u32,
    parent_pid: Option<u32>,
    name: &str,
    memory_resident: u64,
    cpu_per_core: f32,
) -> ProcessSample {
    ProcessSample {
        id: ProcessId::new(pid, 1_000 + pid as u64),
        parent_pid,
        name: name.to_string(),
        exe_path: Some(PathBuf::from(format!("/apps/{name}.exe"))),
        cmdline: Some(format!("/apps/{name}.exe --test")),
        user: Some("tester".to_string()),
        status: ProcessStatus::Running,
        cpu_per_core,
        memory_resident,
        memory_virtual: memory_resident * 2,
        memory_gpu: Some(memory_resident / 10),
        disk_bytes_per_sec: Some(4096.0),
        thread_count: None,
        accessible: true,
    }
}

#[cfg(test)]
pub fn snapshot(processes: Vec<ProcessSample>) -> ProcessSnapshot {
    ProcessSnapshot {
        taken_at: SystemTime::UNIX_EPOCH,
        logical_cpus: 8,
        total_memory: 16 * 1024 * 1024 * 1024,
        gpu_memory: Some(GpuMemoryInfo {
            used: 1024,
            total: Some(2048),
        }),
        memory_pressure: Some(MemoryPressure::Normal),
        swap: Some(SwapInfo {
            used: 512,
            total: 4096,
        }),
        page_ins_per_sec: Some(12.5),
        processes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_key_includes_pid_and_start_time() {
        assert_eq!(ProcessId::new(42, 7).key(), "p:42:7");
        assert_ne!(ProcessId::new(42, 7), ProcessId::new(42, 8));
    }

    #[test]
    fn cpu_normalization_divides_by_logical_cpus() {
        let p = sample(1, None, "a", 0, 200.0);
        assert!((p.cpu_normalized(4) - 50.0).abs() < 1e-6);
        assert_eq!(p.cpu_normalized(0), 0.0);
    }

    #[test]
    fn snapshot_totals_sum_processes() {
        let snap = snapshot(vec![
            sample(1, None, "a", 100, 10.0),
            sample(2, Some(1), "b", 200, 20.0),
        ]);
        assert_eq!(snap.process_count(), 2);
        assert_eq!(snap.total_memory_resident(), 300);
        assert!((snap.total_cpu_per_core() - 30.0).abs() < 1e-6);
        assert!((snap.total_cpu_normalized() - 3.75).abs() < 1e-6);
    }

    #[test]
    fn total_gpu_memory_sums_only_known_values() {
        let mut a = sample(1, None, "a", 100, 0.0);
        let mut b = sample(2, Some(1), "b", 200, 0.0);
        let mut c = sample(3, Some(1), "c", 300, 0.0);
        a.memory_gpu = Some(1000);
        b.memory_gpu = None;
        c.memory_gpu = Some(500);

        let snap = snapshot(vec![a, b, c]);

        assert_eq!(snap.total_memory_gpu(), Some(1500));
    }

    #[test]
    fn total_gpu_memory_is_none_without_any_known_value() {
        let mut a = sample(1, None, "a", 100, 0.0);
        a.memory_gpu = None;
        assert_eq!(snapshot(vec![a]).total_memory_gpu(), None);
        assert_eq!(snapshot(Vec::new()).total_memory_gpu(), None);
    }

    #[test]
    fn page_in_rate_divides_by_real_elapsed_time() {
        // Known answer: 400 page-ins over 2 s is 200/s.
        assert_eq!(
            page_in_rate(Some(1_000), Some(1_400), Duration::from_secs(2)),
            Some(200.0)
        );
        // Sub-second intervals are honoured, not rounded to whole seconds.
        assert_eq!(
            page_in_rate(Some(0), Some(250), Duration::from_millis(500)),
            Some(500.0)
        );
        assert_eq!(
            page_in_rate(Some(7), Some(7), Duration::from_secs(1)),
            Some(0.0)
        );
    }

    #[test]
    fn page_in_rate_refuses_what_it_cannot_measure() {
        let one_second = Duration::from_secs(1);
        assert_eq!(page_in_rate(None, Some(10), one_second), None);
        assert_eq!(page_in_rate(Some(10), None, one_second), None);
        assert_eq!(
            page_in_rate(Some(10), Some(20), Duration::ZERO),
            None,
            "a zero interval must not divide by zero"
        );
        assert_eq!(
            page_in_rate(Some(100), Some(50), one_second),
            None,
            "a counter reset is not a negative rate"
        );
    }

    #[test]
    fn io_rate_divides_by_real_elapsed_time() {
        assert_eq!(io_rate(1_000, Duration::from_secs(2)), Some(500.0));
        assert_eq!(
            io_rate(250, Duration::from_millis(500)),
            Some(500.0),
            "sub-second intervals must not be rounded to one second"
        );
        assert_eq!(io_rate(0, Duration::from_secs(1)), Some(0.0));
    }

    #[test]
    fn io_rate_refuses_a_zero_interval() {
        assert_eq!(io_rate(1_000, Duration::ZERO), None);
    }

    #[test]
    fn swap_used_is_clamped_to_total() {
        // The two figures come from separate reads; a resize between them must
        // not produce a nonsensical used > total.
        assert_eq!(
            SwapInfo::new(900, 800),
            Some(SwapInfo {
                used: 800,
                total: 800
            })
        );
        assert_eq!(
            SwapInfo::new(100, 4096),
            Some(SwapInfo {
                used: 100,
                total: 4096
            })
        );
    }

    #[test]
    fn a_machine_without_swap_reports_nothing() {
        assert_eq!(SwapInfo::new(0, 0), None);
    }
}
