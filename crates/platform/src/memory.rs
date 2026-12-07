//! The process's memory: giving freed heap back to the system, and reading how much is resident,
//! for the idle give-back and for the measurements in `docs/dev/measurements.md`. On Linux through
//! glibc's `malloc_trim` and `/proc/self/status`; on Windows through the process heap, which
//! Rust's allocator uses there, and the process's memory counters.

/// Returns free heap memory to the system. On glibc `malloc_trim`. On Windows Rust's
/// allocator takes its memory from the process heap (`HeapAlloc`), and `HeapCompact` joins
/// its free blocks and decommits the large free ones; big blocks the heap took straight from
/// the system went back when they were freed. Elsewhere it does nothing.
pub fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: malloc_trim only returns free memory to the system.
        unsafe { libc::malloc_trim(0) };
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapCompact};
        // SAFETY: the process heap lives as long as the process; HeapCompact only rearranges
        // and decommits its free blocks, and with flags 0 it takes the heap's own lock.
        unsafe {
            let heap = GetProcessHeap();
            if !heap.is_null() {
                HeapCompact(heap, 0);
            }
        }
    }
}

/// The resident set size in bytes (`VmRSS`; on Windows the working set), or `None` where it
/// cannot be read.
pub fn rss() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        rss_in(&status)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: an all-zero PROCESS_MEMORY_COUNTERS is a valid value of plain integers.
        let mut c: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        c.cb = size;
        // SAFETY: the pseudo handle of this process needs no closing; `c` is `size` bytes.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size) };
        (ok != 0).then_some(c.WorkingSetSize as u64)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    None
}

/// `VmRSS` from the text of `/proc/self/status`, in bytes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn rss_in(status: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line["VmRSS:".len()..].trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kb * 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_vmrss() {
        assert_eq!(rss_in("Name:\tx\nVmRSS:\t   12345 kB\nVmData: 1 kB\n"), Some(12345 * 1024));
        assert_eq!(rss_in("Name:\tx\n"), None);
    }

    /// The resident size grows by about what is touched, and trimming does not fail.
    #[test]
    fn rss_follows_touched_memory() {
        let before = rss().expect("the resident size");
        let block = std::hint::black_box(vec![1u8; 64 << 20]);
        let after = rss().unwrap();
        assert!(after >= before + (48 << 20), "{before} -> {after}");
        drop(block);
        trim();
        assert!(rss().unwrap() > 0);
    }
}
