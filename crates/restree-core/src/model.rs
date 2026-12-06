use std::path::PathBuf;
use std::time::SystemTime;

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
    /// Virtual address space bytes.
    pub memory_virtual: u64,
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

/// Immutable result of one sampling cycle.
#[derive(Clone, Debug)]
pub struct ProcessSnapshot {
    pub taken_at: SystemTime,
    pub logical_cpus: usize,
    pub total_memory: u64,
    pub processes: Vec<ProcessSample>,
}

impl ProcessSnapshot {
    pub fn process_count(&self) -> usize {
        self.processes.len()
    }

    pub fn total_memory_resident(&self) -> u64 {
        self.processes.iter().map(|p| p.memory_resident).sum()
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
}
