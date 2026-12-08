//! Process-wide observations for the GUI timer and benchmark boundaries.
pub struct Usage {
    pub cpu_100ns: u64,
    pub resident_bytes: u64,
    pub peak_resident_bytes: u64,
}

#[cfg(target_os = "linux")]
pub fn sample() -> Option<Usage> {
    use std::{fs, mem::MaybeUninit};
    let mut usage = MaybeUninit::uninit();
    // getrusage writes the whole structure on success.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return None;
    }
    let u = unsafe { usage.assume_init() };
    let ticks = |t: libc::timeval| t.tv_sec as u64 * 10_000_000 + t.tv_usec as u64 * 10;
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let kb = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    Some(Usage {
        cpu_100ns: ticks(u.ru_stime) + ticks(u.ru_utime),
        resident_bytes: kb * 1024,
        peak_resident_bytes: u.ru_maxrss as u64 * 1024,
    })
}
#[cfg(windows)]
pub fn sample() -> Option<Usage> {
    use windows::Win32::{
        Foundation::FILETIME,
        System::{ProcessStatus::*, Threading::*},
    };
    // The process pseudo-handle requires no CloseHandle. Output objects are valid
    // for the duration of both calls; no pointer escapes this scope.
    unsafe {
        let process = GetCurrentProcess();
        let mut mem = PROCESS_MEMORY_COUNTERS::default();
        GetProcessMemoryInfo(
            process,
            &mut mem,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
        .ok()?;
        let mut times = [FILETIME::default(); 4];
        let [c, e, k, u] = &mut times;
        GetProcessTimes(process, c, e, k, u).ok()?;
        let ticks = |v: FILETIME| (u64::from(v.dwHighDateTime) << 32) | u64::from(v.dwLowDateTime);
        Some(Usage {
            cpu_100ns: ticks(*k) + ticks(*u),
            resident_bytes: mem.WorkingSetSize as u64,
            peak_resident_bytes: mem.PeakWorkingSetSize as u64,
        })
    }
}
#[cfg(not(any(windows, target_os = "linux")))]
pub fn sample() -> Option<Usage> {
    None
}
