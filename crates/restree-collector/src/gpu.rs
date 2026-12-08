//! Per-process and device-level GPU memory sampling.
//!
//! Two different figures are reported:
//!
//! * per-process GPU memory for the `GPU memory` treemap metric (Windows only);
//! * device-level used memory for the status bar (Windows and macOS).
//!
//! Windows reads both from the Performance Data Helper (PDH) counters that Task
//! Manager uses: `GPU Process Memory` per process and `GPU Adapter Memory` per
//! adapter. macOS has no public per-process GPU memory API — `rusage_info_v6`
//! carries physical and neural footprints but no graphics footprint, and the
//! `task_vm_info` graphics ledger needs a task port that requires entitlements —
//! so only the device-level figure from IOKit is available there.

use std::collections::HashMap;

use restree_core::GpuMemoryInfo;

/// Device-level GPU memory, or `None` when the platform cannot report it.
pub fn device_memory() -> Option<GpuMemoryInfo> {
    imp::device_memory()
}

/// Per-process GPU memory keyed by PID.
///
/// Empty where the platform exposes no per-process figure; callers then treat
/// the metric as unavailable instead of reporting zero for every process.
pub fn process_memory() -> HashMap<u32, u64> {
    imp::process_memory()
}

/// The PID carried by a PDH counter instance name.
///
/// Real GPU counter instances carry the adapter identity after the PID, for
/// example `pid_25908_luid_0x00000000_0x0000adae_phys_0`, so the PID is the
/// second segment, not the last one. Plain numeric names are accepted too;
/// aggregates such as `_Total` are rejected.
#[cfg(any(windows, test))]
fn pid_from_instance(instance: &str) -> Option<u32> {
    let mut parts = instance.split('_');
    let first = parts.next()?;
    if first == "pid" {
        parts.next()?.parse().ok()
    } else {
        first.parse().ok()
    }
}

/// Merge `(instance name, bytes)` rows into per-PID totals.
///
/// Dedicated and shared usage arrive as separate counter arrays, so rows for the
/// same PID are summed. Rows whose instance is not a PID are ignored.
#[cfg(any(windows, test))]
fn merge_process_rows(rows: impl Iterator<Item = (String, u64)>) -> HashMap<u32, u64> {
    let mut out = HashMap::new();
    for (instance, bytes) in rows {
        if let Some(pid) = pid_from_instance(&instance) {
            let total = out.entry(pid).or_insert(0u64);
            *total = total.saturating_add(bytes);
        }
    }
    out
}

/// Sum reported values, `None` when nothing was reported at all.
///
/// Callers pass only positive values, so `Some(0)` never means "reported zero";
/// it cannot arise from a non-empty input that has already been filtered.
#[cfg(any(windows, target_os = "macos", test))]
fn sum_reported(values: impl Iterator<Item = u64>) -> Option<u64> {
    values.reduce(|a, b| a.saturating_add(b))
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::ptr;

    use restree_core::GpuMemoryInfo;
    use windows_sys::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
        PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W,
        PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    };

    use super::{merge_process_rows, sum_reported};

    fn wide(path: &str) -> Vec<u16> {
        path.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// A PDH query owns the counters added to it and closes them on drop.
    struct Query {
        handle: PDH_HQUERY,
    }

    impl Query {
        fn open() -> Option<Self> {
            let mut handle: PDH_HQUERY = ptr::null_mut();
            let status = unsafe { PdhOpenQueryW(ptr::null(), 0, &mut handle) };
            (status == 0 && !handle.is_null()).then_some(Self { handle })
        }

        fn add(&self, path: &str) -> Option<PDH_HCOUNTER> {
            let path = wide(path);
            let mut counter: PDH_HCOUNTER = ptr::null_mut();
            let status =
                unsafe { PdhAddEnglishCounterW(self.handle, path.as_ptr(), 0, &mut counter) };
            (status == 0 && !counter.is_null()).then_some(counter)
        }

        fn collect(&self) -> bool {
            unsafe { PdhCollectQueryData(self.handle) == 0 }
        }
    }

    impl Drop for Query {
        fn drop(&mut self) {
            unsafe { PdhCloseQuery(self.handle) };
        }
    }

    /// Read every instance of a multi-instance counter as `(instance, bytes)`.
    ///
    /// Instances whose value is missing or not yet initialized are skipped.
    fn collect_array(counter: PDH_HCOUNTER) -> Vec<(String, u64)> {
        let mut size = 0u32;
        let mut count = 0u32;
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_LARGE,
                &mut size,
                &mut count,
                ptr::null_mut(),
            )
        };
        if status != PDH_MORE_DATA || size == 0 || count == 0 {
            return Vec::new();
        }

        // `PDH_FMT_COUNTERVALUE_ITEM_W.szName` points into this same buffer, so
        // it has to be pointer-aligned rather than a byte vector.
        let mut buffer: Vec<usize> =
            vec![0; (size as usize).div_ceil(std::mem::size_of::<usize>())];
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_LARGE,
                &mut size,
                &mut count,
                buffer.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
            )
        };
        if status != 0 {
            return Vec::new();
        }

        let items = unsafe {
            std::slice::from_raw_parts(
                buffer.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
                count as usize,
            )
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let value = item.FmtValue;
            if value.CStatus != PDH_CSTATUS_VALID_DATA && value.CStatus != PDH_CSTATUS_NEW_DATA {
                continue;
            }
            let large = unsafe { value.Anonymous.largeValue };
            if large <= 0 {
                continue;
            }
            let instance = unsafe { wide_string(item.szName) };
            if !instance.is_empty() {
                out.push((instance, large as u64));
            }
        }
        out
    }

    /// Copy a NUL-terminated UTF-16 string out of the PDH buffer.
    unsafe fn wide_string(mut ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let start = ptr;
        while *ptr != 0 {
            ptr = ptr.add(1);
        }
        let len = ptr.offset_from(start) as usize;
        String::from_utf16_lossy(std::slice::from_raw_parts(start, len))
    }

    /// GPU memory per process: `GPU Process Memory` is a multi-instance counter
    /// whose instance name is the PID (for example `pid_1234`).
    pub fn process_memory() -> HashMap<u32, u64> {
        let Some(query) = Query::open() else {
            return HashMap::new();
        };
        let counters = [
            query.add(r"\GPU Process Memory(*)\Dedicated Usage"),
            query.add(r"\GPU Process Memory(*)\Shared Usage"),
        ];
        if counters.iter().all(Option::is_none) {
            return HashMap::new();
        }
        // GPU memory counters are absolute byte totals, not rates, so a single
        // collection is enough.
        if !query.collect() {
            return HashMap::new();
        }

        merge_process_rows(counters.into_iter().flatten().flat_map(collect_array))
    }

    /// Device-level GPU memory, summed over adapters.
    pub fn device_memory() -> Option<GpuMemoryInfo> {
        let query = Query::open()?;
        let counters = [
            query.add(r"\GPU Adapter Memory(*)\Dedicated Usage"),
            query.add(r"\GPU Adapter Memory(*)\Shared Usage"),
        ];
        if counters.iter().all(Option::is_none) || !query.collect() {
            return None;
        }

        sum_reported(
            counters
                .into_iter()
                .flatten()
                .flat_map(collect_array)
                .map(|(_, bytes)| bytes),
        )
        .map(|used| GpuMemoryInfo { used, total: None })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn wide_appends_a_nul_terminator() {
            assert_eq!(wide("ab"), vec![0x61, 0x62, 0]);
            assert_eq!(wide(""), vec![0]);
        }

        #[test]
        fn a_real_counter_array_reads_without_corrupting_names() {
            // Exercises the two-call PDH buffer handling against the live system:
            // the first call reports the size, the second fills the buffer.
            let Some(query) = Query::open() else {
                return;
            };
            let Some(counter) = query.add(r"\GPU Adapter Memory(*)\Dedicated Usage") else {
                return;
            };
            if !query.collect() {
                return;
            }
            for (instance, bytes) in collect_array(counter) {
                assert!(!instance.is_empty());
                assert!(bytes > 0);
                // Adapter instance names are not PID instances.
                assert!(
                    !instance.ends_with(|c: char| c.is_ascii_digit()) || !instance.contains("pid_"),
                    "unexpected GDX instance {instance}"
                );
            }
        }

        #[test]
        fn device_memory_reads_a_plausible_value() {
            if let Some(info) = device_memory() {
                assert!(info.used > 0, "device_memory reported zero bytes");
                assert_eq!(info.total, None);
            }
        }

        #[test]
        fn process_memory_entries_are_positive() {
            // A runner may have no GPU workload at all; only sanity-check rows.
            for (pid, bytes) in process_memory() {
                assert!(bytes > 0, "pid {pid} present with zero bytes");
            }
        }

        #[test]
        fn process_memory_never_lands_on_pid_zero() {
            // The System Idle Process cannot own a GPU allocation. Reading the
            // last segment of `pid_<n>_luid_..._phys_0` put every row on PID 0.
            assert!(!process_memory().contains_key(&0));
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::HashMap;
    use std::ffi::{c_char, c_void, CString};

    use restree_core::GpuMemoryInfo;

    use super::sum_reported;

    type CfTypeRef = *const c_void;
    type CfStringRef = *const c_void;
    type CfDictionaryRef = *const c_void;
    type CfNumberRef = *const c_void;
    type CfAllocatorRef = *const c_void;
    type IoObject = u32;
    type IoIterator = u32;
    type KernReturn = i32;
    type MachPort = u32;

    const KERN_SUCCESS: KernReturn = 0;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_LONG_LONG_TYPE: i32 = 11;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFAllocatorDefault: CfAllocatorRef;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;

        fn CFStringCreateWithCString(
            alloc: CfAllocatorRef,
            c_str: *const c_char,
            encoding: u32,
        ) -> CfStringRef;
        fn CFDictionaryGetValue(dict: CfDictionaryRef, key: *const c_void) -> CfTypeRef;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFNumberGetValue(number: CfNumberRef, kind: i32, value: *mut c_void) -> u8;
        fn CFGetTypeID(cf: CfTypeRef) -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFRelease(cf: CfTypeRef);
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        static kIOMainPortDefault: MachPort;

        fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingServices(
            port: MachPort,
            matching: *mut c_void,
            existing: *mut IoIterator,
        ) -> KernReturn;
        fn IOIteratorNext(iterator: IoIterator) -> IoObject;
        fn IORegistryEntryCreateCFProperty(
            entry: IoObject,
            key: CfStringRef,
            alloc: CfAllocatorRef,
            options: u32,
        ) -> CfTypeRef;
        fn IOObjectRelease(object: IoObject) -> KernReturn;
    }

    fn cf_string(text: &str) -> Option<CfStringRef> {
        let text = CString::new(text).ok()?;
        let string = unsafe {
            CFStringCreateWithCString(
                kCFAllocatorDefault,
                text.as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        (!string.is_null()).then_some(string)
    }

    /// Numeric value of `key` inside `dict`, when present and a CFNumber.
    fn number(dict: CfDictionaryRef, key: &str) -> Option<i64> {
        let key = cf_string(key)?;
        let value = unsafe { CFDictionaryGetValue(dict, key) };
        unsafe { CFRelease(key) };
        if value.is_null() || unsafe { CFGetTypeID(value) } != unsafe { CFNumberGetTypeID() } {
            return None;
        }
        let mut out = 0i64;
        let ok = unsafe {
            CFNumberGetValue(
                value,
                K_CF_NUMBER_LONG_LONG_TYPE,
                &mut out as *mut i64 as *mut c_void,
            )
        };
        (ok != 0).then_some(out)
    }

    /// The `PerformanceStatistics` dictionary of one accelerator.
    fn statistics(entry: IoObject) -> Option<CfDictionaryRef> {
        let key = cf_string("PerformanceStatistics")?;
        let value = unsafe { IORegistryEntryCreateCFProperty(entry, key, kCFAllocatorDefault, 0) };
        unsafe { CFRelease(key) };
        if value.is_null() || unsafe { CFGetTypeID(value) } != unsafe { CFDictionaryGetTypeID() } {
            return None;
        }
        Some(value)
    }

    /// GPU memory in use, summed over every accelerator.
    ///
    /// On Apple silicon `In use system memory` is the unified-memory working set;
    /// `In use system memory (driver)` adds allocations held by the driver.
    /// macOS reports no GPU capacity, so `total` stays unknown.
    pub fn device_memory() -> Option<GpuMemoryInfo> {
        sum_reported(reported_usage()).map(|used| GpuMemoryInfo { used, total: None })
    }

    /// Every positive usage figure the accelerators report.
    fn reported_usage() -> impl Iterator<Item = u64> {
        let mut readings = Vec::new();

        unsafe {
            let matching = IOServiceMatching(c"IOAccelerator".as_ptr());
            if matching.is_null() {
                return readings.into_iter();
            }
            let mut iterator: IoIterator = 0;
            if IOServiceGetMatchingServices(kIOMainPortDefault, matching, &mut iterator)
                != KERN_SUCCESS
            {
                return readings.into_iter();
            }

            loop {
                let entry = IOIteratorNext(iterator);
                if entry == 0 {
                    break;
                }
                if let Some(dict) = statistics(entry) {
                    for key in ["In use system memory", "In use system memory (driver)"] {
                        if let Some(value) = number(dict, key) {
                            if value > 0 {
                                readings.push(value as u64);
                            }
                        }
                    }
                    CFRelease(dict);
                }
                IOObjectRelease(entry);
            }
            IOObjectRelease(iterator);
        }

        readings.into_iter()
    }

    /// macOS exposes no per-process GPU memory figure.
    pub fn process_memory() -> HashMap<u32, u64> {
        HashMap::new()
    }

    // Referenced by link name only; keep the dictionary callbacks from being
    // reported as unused statics.
    #[allow(dead_code)]
    fn link_callbacks() {
        let _ = (
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        );
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[link(name = "CoreFoundation", kind = "framework")]
        extern "C" {
            fn CFDictionaryCreate(
                allocator: CfAllocatorRef,
                keys: *const *const c_void,
                values: *const *const c_void,
                num_values: isize,
                key_callbacks: *const c_void,
                value_callbacks: *const c_void,
            ) -> CfDictionaryRef;
            fn CFNumberCreate(
                allocator: CfAllocatorRef,
                the_type: i32,
                value_ptr: *const c_void,
            ) -> CfNumberRef;
        }

        /// A synthetic dictionary whose members are released on drop, so the
        /// reader is tested against real CoreFoundation objects rather than
        /// hand-rolled memory.
        struct TestDict {
            dict: CfDictionaryRef,
            keys: Vec<CfStringRef>,
            numbers: Vec<CfNumberRef>,
            strings: Vec<CfStringRef>,
        }

        impl TestDict {
            fn new(numbers: &[(&str, i64)], strings: &[(&str, &str)]) -> Self {
                let mut keys = Vec::new();
                let mut values: Vec<CfTypeRef> = Vec::new();
                let mut number_refs = Vec::new();
                let mut string_refs = Vec::new();

                for (key, value) in numbers {
                    let key_ref = cf_string(key).expect("key string");
                    let number_ref = unsafe {
                        CFNumberCreate(
                            kCFAllocatorDefault,
                            K_CF_NUMBER_LONG_LONG_TYPE,
                            value as *const i64 as *const c_void,
                        )
                    };
                    assert!(!number_ref.is_null(), "CFNumberCreate failed");
                    keys.push(key_ref);
                    number_refs.push(number_ref);
                    values.push(number_ref as CfTypeRef);
                }
                for (key, value) in strings {
                    let key_ref = cf_string(key).expect("key string");
                    let value_ref = cf_string(value).expect("value string");
                    keys.push(key_ref);
                    string_refs.push(value_ref);
                    values.push(value_ref as CfTypeRef);
                }

                assert!(!keys.is_empty(), "a test dictionary needs entries");
                let dict = unsafe {
                    CFDictionaryCreate(
                        kCFAllocatorDefault,
                        keys.as_ptr(),
                        values.as_ptr(),
                        keys.len() as isize,
                        &raw const kCFTypeDictionaryKeyCallBacks,
                        &raw const kCFTypeDictionaryValueCallBacks,
                    )
                };
                assert!(!dict.is_null(), "CFDictionaryCreate failed");
                Self {
                    dict,
                    keys,
                    numbers: number_refs,
                    strings: string_refs,
                }
            }

            /// A dictionary holding one string key mapped to a dictionary value.
            fn new_with_dict(key: &str, value: CfDictionaryRef) -> Self {
                let key_ref = cf_string(key).expect("key string");
                let keys = [key_ref];
                let values: [CfTypeRef; 1] = [value as CfTypeRef];
                let dict = unsafe {
                    CFDictionaryCreate(
                        kCFAllocatorDefault,
                        keys.as_ptr(),
                        values.as_ptr(),
                        1,
                        &raw const kCFTypeDictionaryKeyCallBacks,
                        &raw const kCFTypeDictionaryValueCallBacks,
                    )
                };
                assert!(!dict.is_null(), "CFDictionaryCreate failed");
                Self {
                    dict,
                    keys: vec![key_ref],
                    numbers: Vec::new(),
                    strings: Vec::new(),
                }
            }
        }

        impl Drop for TestDict {
            fn drop(&mut self) {
                unsafe {
                    for key in &self.keys {
                        CFRelease(*key);
                    }
                    for number in &self.numbers {
                        CFRelease(*number);
                    }
                    for string in &self.strings {
                        CFRelease(*string);
                    }
                    CFRelease(self.dict);
                }
            }
        }

        #[test]
        fn number_reads_a_numeric_entry() {
            let dict = TestDict::new(&[("In use system memory", 1234)], &[]);
            assert_eq!(number(dict.dict, "In use system memory"), Some(1234));
        }

        #[test]
        fn number_reads_every_entry_independently() {
            let dict = TestDict::new(
                &[
                    ("In use system memory", 4096),
                    ("In use system memory (driver)", 512),
                ],
                &[],
            );
            assert_eq!(number(dict.dict, "In use system memory"), Some(4096));
            assert_eq!(
                number(dict.dict, "In use system memory (driver)"),
                Some(512)
            );
        }

        #[test]
        fn number_rejects_a_missing_key() {
            let dict = TestDict::new(&[("present", 1)], &[]);
            assert_eq!(number(dict.dict, "absent"), None);
        }

        #[test]
        fn number_rejects_a_non_numeric_value() {
            // The type check exists to avoid reading a CFString as a number.
            let dict = TestDict::new(&[], &[("model", "Apple M5")]);
            assert_eq!(number(dict.dict, "model"), None);
        }

        #[test]
        fn number_rejects_a_non_numeric_value_that_is_a_dictionary() {
            // A dictionary value is a CFDictionary, not a CFNumber.
            let inner = TestDict::new(&[("x", 1)], &[]);
            let outer = TestDict::new_with_dict("nested", inner.dict);
            assert_eq!(number(outer.dict, "nested"), None);
        }

        #[test]
        fn cf_string_creates_a_real_cfstring() {
            let string = cf_string("PerformanceStatistics").expect("string");
            assert!(!string.is_null());
            // A string is not a number, so the type check in `number` rejects it.
            let dict = TestDict::new(&[], &[("k", "v")]);
            assert_eq!(number(dict.dict, "k"), None);
            unsafe { CFRelease(string) };
        }

        #[test]
        fn a_real_accelerator_exposes_the_usage_key() {
            // Live check against this machine; skipped where there is no GPU
            // accelerator visible (for example some CI virtual machines).
            unsafe {
                let matching = IOServiceMatching(c"IOAccelerator".as_ptr());
                if matching.is_null() {
                    return;
                }
                let mut iterator: IoIterator = 0;
                if IOServiceGetMatchingServices(kIOMainPortDefault, matching, &mut iterator)
                    != KERN_SUCCESS
                {
                    return;
                }
                loop {
                    let entry = IOIteratorNext(iterator);
                    if entry == 0 {
                        break;
                    }
                    let dict = statistics(entry);
                    IOObjectRelease(entry);
                    if let Some(dict) = dict {
                        let used = number(dict, "In use system memory");
                        CFRelease(dict);
                        IOObjectRelease(iterator);
                        assert!(
                            used.is_some(),
                            "a real accelerator should expose In use system memory"
                        );
                        return;
                    }
                }
                IOObjectRelease(iterator);
            }
        }

        #[test]
        fn device_memory_reports_no_capacity_on_macos() {
            if let Some(info) = device_memory() {
                assert!(info.used > 0, "device_memory reported zero bytes");
                assert_eq!(info.total, None, "macOS reports no GPU capacity");
            }
        }

        #[test]
        fn device_memory_is_the_sum_of_reported_readings() {
            let mut readings = reported_usage().peekable();
            if readings.peek().is_none() {
                return;
            }
            let all: Vec<u64> = readings.collect();
            let expected: u64 = all.iter().copied().sum();
            assert_eq!(device_memory().map(|info| info.used), Some(expected));
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use std::collections::HashMap;

    use restree_core::GpuMemoryInfo;

    pub fn device_memory() -> Option<GpuMemoryInfo> {
        None
    }

    pub fn process_memory() -> HashMap<u32, u64> {
        HashMap::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_is_taken_from_the_instance_name() {
        assert_eq!(pid_from_instance("pid_1234"), Some(1234));
        assert_eq!(pid_from_instance("pid_0"), Some(0));
        assert_eq!(pid_from_instance("1234"), Some(1234));
    }

    #[test]
    fn pid_is_taken_from_a_full_gpu_instance_name() {
        // The live counter appends the adapter identity after the PID; taking
        // the last segment would read the `phys` index instead.
        assert_eq!(
            pid_from_instance("pid_25908_luid_0x00000000_0x0000adae_phys_0"),
            Some(25908)
        );
        assert_eq!(
            pid_from_instance("pid_1234_luid_0x00000000_0x0000adae_phys_1"),
            Some(1234)
        );
    }

    #[test]
    fn instances_without_a_trailing_number_are_rejected() {
        assert_eq!(pid_from_instance("pid_"), None);
        assert_eq!(pid_from_instance("pid_abc"), None);
        assert_eq!(pid_from_instance("_Total"), None);
        assert_eq!(pid_from_instance(""), None);
    }

    #[test]
    fn rows_for_the_same_pid_are_summed() {
        let rows = [
            ("pid_10".to_string(), 100u64),
            ("pid_10".to_string(), 25),
            ("pid_11".to_string(), 7),
        ];
        let merged = merge_process_rows(rows.into_iter());
        assert_eq!(merged.get(&10), Some(&125));
        assert_eq!(merged.get(&11), Some(&7));
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn non_pid_instances_are_dropped_from_the_merge() {
        let rows = [("pid_10".to_string(), 100u64), ("_Total".to_string(), 100)];
        let merged = merge_process_rows(rows.into_iter());
        assert_eq!(merged.len(), 1);
        assert_eq!(merged.get(&10), Some(&100));
    }

    #[test]
    fn merged_totals_saturate_instead_of_overflowing() {
        let rows = [("pid_1".to_string(), u64::MAX), ("pid_1".to_string(), 1)];
        let merged = merge_process_rows(rows.into_iter());
        assert_eq!(merged.get(&1), Some(&u64::MAX));
    }

    #[test]
    fn summing_nothing_reports_nothing() {
        assert_eq!(sum_reported(std::iter::empty()), None);
    }

    #[test]
    fn summing_reports_the_total() {
        assert_eq!(sum_reported([1u64, 2, 3].into_iter()), Some(6));
        assert_eq!(sum_reported([u64::MAX, 5].into_iter()), Some(u64::MAX));
    }
}
