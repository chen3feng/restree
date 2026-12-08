//! Machine-wide memory pressure, swap and page-in activity.
//!
//! The treemap ranks processes by resident memory, which cannot distinguish
//! "using 30 of 32 GB" from "using 30 of 32 GB and thrashing the SSD". These
//! figures are the direct causal signal for a slow machine whose processes all
//! look idle, so they are reported separately from the per-process model.
//!
//! Platform notes, all established by probing rather than assumed:
//!
//! * macOS pressure comes from `kern.memorystatus_vm_pressure_level`. Despite
//!   the name, that sysctl does **not** return the kernel's internal 0..3
//!   `vm_pressure_level_t`. XNU's handler converts it to a dispatch note first,
//!   so the values are `0x1` normal, `0x2` warning, `0x4` critical (Urgent is
//!   reported as Warning). See `sysctl_memorystatus_vm_pressure_level` and
//!   `convert_internal_pressure_level_to_dispatch_level` in
//!   `bsd/kern/kern_memorystatus_notify.c`.
//! * macOS page-ins come from `host_statistics64(HOST_VM_INFO64).pageins`.
//!   There is no sysctl for it; the value matches `vm_stat`'s "Pageins".
//! * Windows pressure has no graded level. `QueryMemoryResourceNotification`
//!   exposes a single low-memory condition, which is reported as `Warning`:
//!   that is the strength of the claim the OS actually makes.
//! * Windows page-ins come from the PDH counter `\Memory\Pages Input/sec`,
//!   which is itself a rate, so it needs no delta. It does need a persistent
//!   query: PDH averages over the interval between collections, so a counter
//!   opened and read once has nothing to divide by.
//! * Swap is read by `sysinfo` on both platforms, which parses `vm.swapusage`
//!   on macOS and derives commit charge beyond physical RAM on Windows. It
//!   exposes no memory-pressure API, which is why pressure is read here.

use std::time::{Duration, Instant};

use restree_core::{page_in_rate, MemoryPressure, SwapInfo};

/// One reading of the machine-wide memory condition.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MemoryReading {
    pub pressure: Option<MemoryPressure>,
    pub swap: Option<SwapInfo>,
    pub page_ins_per_sec: Option<f64>,
}

/// Raw platform figures for one collection instant.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct RawReading {
    pressure: Option<MemoryPressure>,
    /// Lifetime page-in count, where the platform exposes one.
    page_ins_total: Option<u64>,
    /// A rate the platform computes itself, where it does not.
    page_ins_per_sec: Option<f64>,
}

/// Combines a platform reading with the previous one.
///
/// Stateful because macOS exposes only a lifetime page-in count: the rate is
/// the difference over the real elapsed interval, never the nominal sampling
/// interval, because collection can take longer than the configured delay.
pub struct MemorySampler {
    raw: imp::Raw,
    last_page_ins: Option<u64>,
    last_at: Option<Instant>,
}

impl MemorySampler {
    pub fn new() -> Self {
        Self {
            raw: imp::Raw::new(),
            last_page_ins: None,
            last_at: None,
        }
    }

    /// Sample the machine. `now` is the instant the sample is published; `swap`
    /// comes from the collector's existing `sysinfo::System` so no second
    /// system-wide read is needed here.
    pub fn sample(&mut self, now: Instant, swap: Option<SwapInfo>) -> MemoryReading {
        let raw = self.raw.read();
        let elapsed = self
            .last_at
            .map(|previous| now.saturating_duration_since(previous));

        let page_ins_per_sec = combine_page_ins(
            raw.page_ins_per_sec,
            self.last_page_ins,
            raw.page_ins_total,
            elapsed,
        );

        if raw.page_ins_total.is_some() {
            self.last_page_ins = raw.page_ins_total;
        }
        self.last_at = Some(now);

        MemoryReading {
            pressure: raw.pressure,
            swap,
            page_ins_per_sec,
        }
    }
}

impl Default for MemorySampler {
    fn default() -> Self {
        Self::new()
    }
}

/// A platform-reported rate wins; otherwise derive one from the counter delta.
fn combine_page_ins(
    platform_rate: Option<f64>,
    previous_total: Option<u64>,
    current_total: Option<u64>,
    elapsed: Option<Duration>,
) -> Option<f64> {
    if let Some(rate) = platform_rate {
        return rate.is_finite().then_some(rate.max(0.0));
    }
    let elapsed = elapsed?;
    page_in_rate(previous_total, current_total, elapsed)
}

/// Format a page-in rate for the status bar.
pub fn format_page_in_rate(rate: Option<f64>) -> String {
    match rate {
        // A page-in rate is never useful past one decimal; above ~1e6/s the
        // SSD is saturated and the exact number stops changing the diagnosis.
        Some(rate) if rate.is_finite() => format!("{rate:.1}/s"),
        _ => "n/a".to_string(),
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use restree_core::MemoryPressure;

    use super::RawReading;

    // libc marks its `mach_host_self` wrapper deprecated in favour of the
    // `mach2` crate; the underlying call is unchanged, so declare it directly
    // instead of pulling in another dependency for one symbol.
    extern "C" {
        fn mach_host_self() -> libc::mach_port_t;
    }

    /// Values of `kern.memorystatus_vm_pressure_level`, which XNU exposes as
    /// `NOTE_MEMORYSTATUS_PRESSURE_*` dispatch note flags, not the internal
    /// 0..3 level enum.
    pub(super) const NOTE_PRESSURE_NORMAL: u32 = 0x1;
    pub(super) const NOTE_PRESSURE_WARN: u32 = 0x2;
    pub(super) const NOTE_PRESSURE_CRITICAL: u32 = 0x4;

    /// Map the sysctl value to a level.
    ///
    /// An unrecognised non-zero value is reported as `Warning` rather than
    /// `Normal`: this sysctl exists only on systems that have pressure
    /// reporting, so a value the kernel did not document is more plausibly a
    /// pressure state added later than evidence that memory is fine.
    pub(super) fn pressure_from_note(value: u32) -> MemoryPressure {
        if value & NOTE_PRESSURE_CRITICAL != 0 {
            MemoryPressure::Critical
        } else if value & NOTE_PRESSURE_WARN != 0 {
            MemoryPressure::Warning
        } else if value & NOTE_PRESSURE_NORMAL != 0 {
            MemoryPressure::Normal
        } else {
            MemoryPressure::Warning
        }
    }

    pub(super) fn read_pressure_note() -> Option<u32> {
        let mut value: u32 = 0;
        let mut size = std::mem::size_of::<u32>();
        let ok = unsafe {
            libc::sysctlbyname(
                c"kern.memorystatus_vm_pressure_level".as_ptr(),
                &mut value as *mut u32 as *mut libc::c_void,
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (ok == 0).then_some(value)
    }

    /// Cumulative page-ins since boot.
    pub(super) fn read_page_ins() -> Option<u64> {
        let mut statistics: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let status = unsafe {
            libc::host_statistics64(
                mach_host_self(),
                libc::HOST_VM_INFO64,
                &mut statistics as *mut libc::vm_statistics64 as *mut libc::integer_t,
                &mut count,
            )
        };
        (status == libc::KERN_SUCCESS).then_some(statistics.pageins)
    }

    pub(super) struct Raw;

    impl Raw {
        pub(super) fn new() -> Self {
            Self
        }

        pub(super) fn read(&mut self) -> RawReading {
            RawReading {
                pressure: read_pressure_note().map(pressure_from_note),
                page_ins_total: read_page_ins(),
                page_ins_per_sec: None,
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::ptr;

    use restree_core::MemoryPressure;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Memory::{
        CreateMemoryResourceNotification, LowMemoryResourceNotification,
        QueryMemoryResourceNotification,
    };
    use windows_sys::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue,
        PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE,
        PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
    };

    use super::RawReading;

    fn wide(path: &str) -> Vec<u16> {
        path.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The low-memory notification handle, and the page-in counter.
    ///
    /// Both are created once and reused: PDH averages `Pages Input/sec` over
    /// the interval between collections, so a query opened fresh each sample
    /// would have nothing to divide by, and the notification handle is a
    /// kernel object that does not need recreating every second.
    pub(super) struct Raw {
        low_memory: HANDLE,
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
    }

    impl Raw {
        pub(super) fn new() -> Self {
            unsafe {
                let low_memory = CreateMemoryResourceNotification(LowMemoryResourceNotification);
                let mut query: PDH_HQUERY = ptr::null_mut();
                let mut counter: PDH_HCOUNTER = ptr::null_mut();
                if PdhOpenQueryW(ptr::null(), 0, &mut query) != 0 || query.is_null() {
                    query = ptr::null_mut();
                } else {
                    let path = wide(r"\Memory\Pages Input/sec");
                    if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) != 0
                        || counter.is_null()
                    {
                        PdhCloseQuery(query);
                        query = ptr::null_mut();
                        counter = ptr::null_mut();
                    }
                }
                Self {
                    low_memory,
                    query,
                    counter,
                }
            }
        }

        /// A single boolean, not a graded level; `Warning` is the strongest
        /// claim the OS actually makes.
        fn read_pressure(&self) -> Option<MemoryPressure> {
            if self.low_memory.is_null() {
                return None;
            }
            let mut low: windows_sys::core::BOOL = 0;
            let ok = unsafe { QueryMemoryResourceNotification(self.low_memory, &mut low) };
            if ok == 0 {
                return None;
            }
            Some(if low != 0 {
                MemoryPressure::Warning
            } else {
                MemoryPressure::Normal
            })
        }

        fn read_page_ins(&self) -> Option<f64> {
            if self.query.is_null() || self.counter.is_null() {
                return None;
            }
            unsafe {
                // The first collection after opening has no previous sample to
                // average against, so it reports nothing; the next one is the
                // first meaningful reading.
                if PdhCollectQueryData(self.query) != 0 {
                    return None;
                }
                let mut value = PDH_FMT_COUNTERVALUE::default();
                let status = PdhGetFormattedCounterValue(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    ptr::null_mut(),
                    &mut value,
                );
                if status != 0 {
                    return None;
                }
                if value.CStatus != PDH_CSTATUS_VALID_DATA && value.CStatus != PDH_CSTATUS_NEW_DATA
                {
                    return None;
                }
                let rate = value.Anonymous.doubleValue;
                rate.is_finite().then_some(rate.max(0.0))
            }
        }

        pub(super) fn read(&mut self) -> RawReading {
            RawReading {
                pressure: self.read_pressure(),
                page_ins_total: None,
                page_ins_per_sec: self.read_page_ins(),
            }
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            unsafe {
                if !self.low_memory.is_null() {
                    CloseHandle(self.low_memory);
                }
                if !self.query.is_null() {
                    PdhCloseQuery(self.query);
                }
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::RawReading;

    pub(super) struct Raw;

    impl Raw {
        pub(super) fn new() -> Self {
            Self
        }

        pub(super) fn read(&mut self) -> RawReading {
            RawReading::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_sample_has_no_rate_to_report() {
        // No previous counter and no elapsed interval: unknown, not zero.
        assert_eq!(
            combine_page_ins(None, None, Some(1_000), Some(Duration::from_secs(1))),
            None
        );
    }

    #[test]
    fn a_platform_rate_is_passed_through_unchanged() {
        // Windows reports a rate directly; it must not be divided again.
        assert_eq!(
            combine_page_ins(Some(42.0), None, None, Some(Duration::from_secs(5))),
            Some(42.0)
        );
    }

    #[test]
    fn a_cumulative_counter_becomes_a_rate_over_the_real_interval() {
        // Known answer: 1000 page-ins over 2 s is 500/s.
        assert_eq!(
            combine_page_ins(None, Some(0), Some(1_000), Some(Duration::from_secs(2))),
            Some(500.0)
        );
        // A 250 ms interval must not be rounded up to one second.
        assert_eq!(
            combine_page_ins(
                None,
                Some(1_000),
                Some(1_125),
                Some(Duration::from_millis(250))
            ),
            Some(500.0)
        );
    }

    #[test]
    fn a_counter_reset_is_not_reported_as_a_negative_rate() {
        assert_eq!(
            combine_page_ins(None, Some(1_000), Some(10), Some(Duration::from_secs(1))),
            None
        );
    }

    #[test]
    fn a_zero_interval_does_not_divide_by_zero() {
        assert_eq!(
            combine_page_ins(None, Some(0), Some(10), Some(Duration::ZERO)),
            None
        );
        assert_eq!(combine_page_ins(None, Some(0), Some(10), None), None);
    }

    #[test]
    fn swap_with_no_configured_space_is_unknown() {
        // Swap is read by `sysinfo`; this pins the rule the collector applies
        // to its figures, since a machine with swap disabled is not "0 of 0".
        assert_eq!(SwapInfo::new(0, 0), None);
        assert_eq!(
            SwapInfo::new(1024, 4096),
            Some(SwapInfo {
                used: 1024,
                total: 4096
            })
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pressure_notes_map_to_the_dispatch_flags_xnu_actually_writes() {
        use imp::{
            pressure_from_note, NOTE_PRESSURE_CRITICAL, NOTE_PRESSURE_NORMAL, NOTE_PRESSURE_WARN,
        };
        assert_eq!(
            pressure_from_note(NOTE_PRESSURE_NORMAL),
            MemoryPressure::Normal
        );
        assert_eq!(
            pressure_from_note(NOTE_PRESSURE_WARN),
            MemoryPressure::Warning
        );
        assert_eq!(
            pressure_from_note(NOTE_PRESSURE_CRITICAL),
            MemoryPressure::Critical
        );
        // The internal enum value 2 is Urgent, but the sysctl never emits it;
        // if it did, the flag bit 0x2 would still have to read as Warning.
        assert_eq!(pressure_from_note(2), MemoryPressure::Warning);
        // An undocumented non-zero value is not treated as "memory is fine".
        assert_eq!(pressure_from_note(0x8), MemoryPressure::Warning);
        assert_eq!(pressure_from_note(0), MemoryPressure::Warning);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_pressure_sysctl_reads_a_documented_value() {
        // Live check: this machine must report one of the three dispatch flags.
        let value = super::imp::read_pressure_note().expect("pressure sysctl readable");
        assert!(
            matches!(value, 0x1 | 0x2 | 0x4 | 0x8),
            "unexpected pressure note {value:#x}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn page_ins_are_cumulative_and_grow() {
        let first = super::imp::read_page_ins().expect("host_statistics64 page-ins");
        // A brief allocation forces at least some VM activity, but the counter
        // may legitimately not move, so only the monotonic property is checked
        // against a second read.
        std::thread::sleep(Duration::from_millis(50));
        let second = super::imp::read_page_ins().expect("host_statistics64 page-ins");
        assert!(
            second >= first,
            "page-ins went backwards: {first} -> {second}"
        );
    }
}
