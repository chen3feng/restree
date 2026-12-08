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
        let mut out = HashMap::new();
        let Some(query) = Query::open() else {
            return out;
        };
        let counters = [
            query.add(r"\GPU Process Memory(*)\Dedicated Usage"),
            query.add(r"\GPU Process Memory(*)\Shared Usage"),
        ];
        if counters.iter().all(Option::is_none) {
            return out;
        }
        // GPU memory counters are absolute byte totals, not rates, so a single
        // collection is enough.
        if !query.collect() {
            return out;
        }

        for counter in counters.into_iter().flatten() {
            for (instance, bytes) in collect_array(counter) {
                if let Some(pid) = pid_from_instance(&instance) {
                    let total = out.entry(pid).or_insert(0u64);
                    *total = total.saturating_add(bytes);
                }
            }
        }
        out
    }

    fn pid_from_instance(instance: &str) -> Option<u32> {
        instance.rsplit('_').next()?.parse().ok()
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

        let mut used = 0u64;
        let mut reported = false;
        for counter in counters.into_iter().flatten() {
            for (_, bytes) in collect_array(counter) {
                used = used.saturating_add(bytes);
                reported = true;
            }
        }
        reported.then_some(GpuMemoryInfo { used, total: None })
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::HashMap;
    use std::ffi::{c_char, c_void, CString};

    use restree_core::GpuMemoryInfo;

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
        let mut used = 0u64;
        let mut reported = false;

        unsafe {
            let matching = IOServiceMatching(c"IOAccelerator".as_ptr());
            if matching.is_null() {
                return None;
            }
            let mut iterator: IoIterator = 0;
            if IOServiceGetMatchingServices(kIOMainPortDefault, matching, &mut iterator)
                != KERN_SUCCESS
            {
                return None;
            }

            loop {
                let entry = IOIteratorNext(iterator);
                if entry == 0 {
                    break;
                }
                if let Some(dict) = statistics(entry) {
                    let mut entry_used = 0u64;
                    let mut entry_reported = false;
                    for key in ["In use system memory", "In use system memory (driver)"] {
                        if let Some(value) = number(dict, key) {
                            entry_used = entry_used.saturating_add(value.max(0) as u64);
                            entry_reported = true;
                        }
                    }
                    if entry_reported {
                        used = used.saturating_add(entry_used);
                        reported = true;
                    }
                    CFRelease(dict);
                }
                IOObjectRelease(entry);
            }
            IOObjectRelease(iterator);
        }

        reported.then_some(GpuMemoryInfo { used, total: None })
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
