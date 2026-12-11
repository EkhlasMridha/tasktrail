//! The daemon's own memory use, for `tasktrail daemon status` and the step 1 measurements.

/// Working set of this process in bytes, or 0 when unknown.
#[cfg(windows)]
pub fn working_set() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: the pseudo handle of the current process is always valid, and `counters`
    // is a correctly sized, writable struct.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    if ok != 0 {
        counters.WorkingSetSize as u64
    } else {
        0
    }
}

#[cfg(not(windows))]
pub fn working_set() -> u64 {
    0
}
