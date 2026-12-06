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
}

impl ResourceMetric {
    pub const ALL: [Self; 3] = [Self::MemoryResident, Self::CpuPerCore, Self::CpuNormalized];

    pub fn short_name(self) -> &'static str {
        match self {
            Self::MemoryResident => "Memory",
            Self::CpuPerCore => "CPU (core)",
            Self::CpuNormalized => "CPU (norm)",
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
        }
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::MemoryResident => 0,
            Self::CpuPerCore => 1,
            Self::CpuNormalized => 2,
        }
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::MemoryResident),
            1 => Some(Self::CpuPerCore),
            2 => Some(Self::CpuNormalized),
            _ => None,
        }
    }

    pub fn value(self, process: &ProcessSample, snapshot: &ProcessSnapshot) -> f64 {
        match self {
            Self::MemoryResident => process.memory_resident as f64,
            Self::CpuPerCore => process.cpu_per_core as f64,
            Self::CpuNormalized => process.cpu_normalized(snapshot.logical_cpus) as f64,
        }
    }

    pub fn format_value(self, value: f64) -> String {
        match self {
            Self::MemoryResident => format_bytes(value.max(0.0) as u64),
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
    }

    #[test]
    fn u8_round_trip() {
        for metric in ResourceMetric::ALL {
            assert_eq!(ResourceMetric::from_u8(metric.as_u8()), Some(metric));
        }
        assert_eq!(ResourceMetric::from_u8(9), None);
    }
}
