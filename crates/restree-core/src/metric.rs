use crate::format::{format_bytes, format_percent};
use crate::model::{ProcessSample, ProcessSnapshot};

/// A resource that can be shown as treemap area.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResourceMetric {
    /// Working Set on Windows, Resident Memory on macOS.
    MemoryResident,
    /// Percent of one logical CPU; may exceed 100.
    CpuPerCore,
    /// Percent of all logical CPUs combined.
    CpuNormalized,
    /// GPU memory allocated by the process. Windows only.
    MemoryGpu,
}

impl ResourceMetric {
    pub const ALL: [Self; 4] = [
        Self::MemoryResident,
        Self::CpuPerCore,
        Self::CpuNormalized,
        Self::MemoryGpu,
    ];

    /// Whether this metric can be collected on the current platform.
    ///
    /// macOS exposes no per-process GPU memory figure through any public API
    /// (unprivileged `rusage_info` has only physical and neural footprints;
    /// `task_vm_info`'s graphics ledger needs a task port, which requires
    /// entitlements). The per-process metric is therefore Windows-only.
    pub fn is_available(self) -> bool {
        match self {
            Self::MemoryGpu => cfg!(target_os = "windows"),
            Self::MemoryResident | Self::CpuPerCore | Self::CpuNormalized => true,
        }
    }

    /// Explanation shown when the metric is unavailable on this platform.
    pub fn unavailability_hint(self) -> Option<&'static str> {
        match self {
            Self::MemoryGpu if !Self::MemoryGpu.is_available() => Some(
                "Per-process GPU memory is only available on Windows. macOS does not expose \
                 per-process GPU memory through any public API.",
            ),
            _ => None,
        }
    }

    pub fn short_name(self) -> &'static str {
        match self {
            Self::MemoryResident => "Memory",
            Self::CpuPerCore => "CPU (core)",
            Self::CpuNormalized => "CPU (norm)",
            Self::MemoryGpu => "GPU memory",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::MemoryResident => {
                if cfg!(target_os = "windows") {
                    "Working Set (resident)"
                } else {
                    "Resident Memory"
                }
            }
            Self::CpuPerCore => "CPU (per-core equivalent)",
            Self::CpuNormalized => "CPU (normalized)",
            Self::MemoryGpu => "GPU Memory (per-process)",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::MemoryResident => {
                "Physical memory currently resident in the process. Windows reports the \
                 Working Set; macOS reports Resident Memory. Shared pages may be counted \
                 in more than one process, so this is not exclusive physical usage."
            }
            Self::CpuPerCore => {
                "Percent of one logical CPU. Values above 100% mean the process is using \
                 more than one core."
            }
            Self::CpuNormalized => {
                "Percent of all logical CPUs combined. 100% means the process is using the \
                 entire machine."
            }
            Self::MemoryGpu => {
                "GPU memory allocated by the process: dedicated video memory plus shared \
                 system memory, as reported by the Windows GPU performance counters. \
                 macOS exposes no per-process GPU memory figure, so this metric is \
                 unavailable there."
            }
        }
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::MemoryResident => 0,
            Self::CpuPerCore => 1,
            Self::CpuNormalized => 2,
            Self::MemoryGpu => 3,
        }
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::MemoryResident),
            1 => Some(Self::CpuPerCore),
            2 => Some(Self::CpuNormalized),
            3 => Some(Self::MemoryGpu),
            _ => None,
        }
    }

    /// The process's value for this metric. Unknown GPU memory reads as 0 so a
    /// process without a GPU allocation simply gets no rectangle.
    pub fn value(self, process: &ProcessSample, snapshot: &ProcessSnapshot) -> f64 {
        match self {
            Self::MemoryResident => process.memory_resident as f64,
            Self::CpuPerCore => process.cpu_per_core as f64,
            Self::CpuNormalized => process.cpu_normalized(snapshot.logical_cpus) as f64,
            Self::MemoryGpu => process.memory_gpu.unwrap_or(0) as f64,
        }
    }

    pub fn format_value(self, value: f64) -> String {
        match self {
            Self::MemoryResident | Self::MemoryGpu => format_bytes(value.max(0.0) as u64),
            Self::CpuPerCore | Self::CpuNormalized => format_percent(value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{sample, snapshot};

    #[test]
    fn metric_values_are_consistent() {
        let snap = snapshot(vec![sample(1, None, "a", 2048, 50.0)]);
        let p = &snap.processes[0];
        assert_eq!(ResourceMetric::MemoryResident.value(p, &snap), 2048.0);
        assert_eq!(ResourceMetric::CpuPerCore.value(p, &snap), 50.0);
        assert_eq!(ResourceMetric::CpuNormalized.value(p, &snap), 6.25);
        assert_eq!(ResourceMetric::MemoryGpu.value(p, &snap), 204.0);
    }

    #[test]
    fn unknown_gpu_memory_reads_as_zero() {
        let mut p = sample(1, None, "a", 2048, 0.0);
        p.memory_gpu = None;
        let snap = snapshot(vec![p]);
        assert_eq!(
            ResourceMetric::MemoryGpu.value(&snap.processes[0], &snap),
            0.0
        );
    }

    #[test]
    fn gpu_memory_availability_follows_the_platform() {
        let available = ResourceMetric::MemoryGpu.is_available();
        assert_eq!(available, cfg!(target_os = "windows"));
        assert_eq!(
            ResourceMetric::MemoryGpu.unavailability_hint().is_some(),
            !available
        );
        assert!(ResourceMetric::MemoryResident.is_available());
        assert!(ResourceMetric::CpuPerCore.unavailability_hint().is_none());
    }

    #[test]
    fn u8_round_trip() {
        for metric in ResourceMetric::ALL {
            assert_eq!(ResourceMetric::from_u8(metric.as_u8()), Some(metric));
        }
        assert_eq!(ResourceMetric::from_u8(9), None);
    }

    #[test]
    fn gpu_values_use_binary_byte_units() {
        assert_eq!(
            ResourceMetric::MemoryGpu.format_value(1024.0 * 1024.0 * 512.0),
            "512.0 MB"
        );
    }
}
