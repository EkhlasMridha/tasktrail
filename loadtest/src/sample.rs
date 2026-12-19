//! The process sampler (PLAN-33, 33.3.3): every second, memory, CPU time, handles (or
//! open files) and threads of the daemon, the TUI and every agent, and the machine's free
//! memory. Windows: `GetProcessMemoryInfo`, `GetProcessTimes`, `GetProcessHandleCount`,
//! a Toolhelp snapshot for threads and children. Linux: `/proc`.

use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default)]
pub struct ProcSample {
    pub pid: u32,
    /// Working set (Windows) or resident set (Linux), bytes.
    pub rss: u64,
    /// Private bytes (Windows) or anonymous + swapped (Linux), bytes.
    pub private: u64,
    /// User + kernel CPU time so far, seconds.
    pub cpu_secs: f64,
    /// Handles (Windows) or open file descriptors (Linux).
    pub handles: u64,
    pub threads: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Machine {
    pub total_mem: u64,
    pub free_mem: u64,
    /// Committed page file in use (Windows) or swap in use (Linux), bytes.
    pub page_used: u64,
    /// Whole-machine CPU busy time so far, seconds (all cores).
    pub busy_secs: f64,
    pub cores: u32,
}

/// Every process and its parent, by pid.
pub fn parents() -> HashMap<u32, u32> {
    imp::parents()
}

/// `root` and every process below it.
pub fn tree(root: u32, parents: &HashMap<u32, u32>) -> Vec<u32> {
    let mut out = vec![root];
    let mut seen: HashSet<u32> = [root].into();
    let mut i = 0;
    while i < out.len() {
        let p = out[i];
        for (&child, &parent) in parents {
            if parent == p && seen.insert(child) {
                out.push(child);
            }
        }
        i += 1;
    }
    out
}

pub fn proc(pid: u32) -> Option<ProcSample> {
    imp::proc(pid)
}

pub fn machine() -> Machine {
    imp::machine()
}

/// The process's executable name (`tasktraild`, `tasktrail-fake-agent`), without `.exe`.
pub fn name(pid: u32) -> String {
    imp::name(pid)
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    fn ticks() -> f64 {
        100.0 // USER_HZ on every Linux the kit runs on.
    }

    pub fn parents() -> HashMap<u32, u32> {
        let mut m = HashMap::new();
        if let Ok(rd) = std::fs::read_dir("/proc") {
            for e in rd.flatten() {
                let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
                if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                    if let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) {
                        let f: Vec<&str> = rest.split_whitespace().collect();
                        if let Some(pp) = f.get(1).and_then(|s| s.parse().ok()) {
                            m.insert(pid, pp);
                        }
                    }
                }
            }
        }
        m
    }

    pub fn proc(pid: u32) -> Option<ProcSample> {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let kb = |key: &str| -> u64 {
            status.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * 1024
        };
        let threads = status.lines().find(|l| l.starts_with("Threads:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()).unwrap_or(0);
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rest = stat.rsplit_once(')')?.1;
        let f: Vec<&str> = rest.split_whitespace().collect();
        // Fields after the name: state is [0]; utime [11], stime [12].
        let ut: f64 = f.get(11).and_then(|s| s.parse().ok()).unwrap_or(0.0);
        let st: f64 = f.get(12).and_then(|s| s.parse().ok()).unwrap_or(0.0);
        let handles = std::fs::read_dir(format!("/proc/{pid}/fd")).map(|d| d.count() as u64).unwrap_or(0);
        Some(ProcSample { pid, rss: kb("VmRSS:"), private: kb("RssAnon:") + kb("VmSwap:"), cpu_secs: (ut + st) / ticks(), handles, threads })
    }

    pub fn machine() -> Machine {
        let info = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let kb = |key: &str| -> u64 { info.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * 1024 };
        let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
        let cpu: Vec<f64> = stat.lines().next().unwrap_or_default().split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect();
        // user nice system idle iowait irq softirq steal
        let busy = cpu.iter().enumerate().filter(|(i, _)| *i != 3 && *i != 4).map(|(_, v)| v).sum::<f64>() / ticks();
        let cores = stat.lines().filter(|l| l.starts_with("cpu") && l.as_bytes().get(3).is_some_and(|b| b.is_ascii_digit())).count() as u32;
        Machine { total_mem: kb("MemTotal:"), free_mem: kb("MemAvailable:"), page_used: kb("SwapTotal:").saturating_sub(kb("SwapFree:")), busy_secs: busy, cores }
    }

    pub fn name(pid: u32) -> String {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default()
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::{GetProcessHandleCount, GetProcessTimes, GetSystemTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    fn secs(t: &FILETIME) -> f64 {
        (((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64) as f64 / 10_000_000.0
    }

    /// Every process: (pid, parent, threads, exe name).
    fn snapshot() -> Vec<(u32, u32, u32, String)> {
        let mut out = Vec::new();
        unsafe {
            let snap: HANDLE = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE || snap.is_null() {
                return out;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            if Process32FirstW(snap, &mut e) != 0 {
                loop {
                    let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                    let name = String::from_utf16_lossy(&e.szExeFile[..len]);
                    out.push((e.th32ProcessID, e.th32ParentProcessID, e.cntThreads, name));
                    if Process32NextW(snap, &mut e) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
        }
        out
    }

    pub fn parents() -> HashMap<u32, u32> {
        snapshot().into_iter().map(|(p, pp, _, _)| (p, pp)).collect()
    }

    pub fn proc(pid: u32) -> Option<ProcSample> {
        let threads = snapshot().into_iter().find(|(p, ..)| *p == pid).map(|(_, _, t, _)| t as u64).unwrap_or(0);
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut m: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            m.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let mem_ok = GetProcessMemoryInfo(h, &mut m, m.cb) != 0;
            let (mut c, mut x, mut k, mut u): (FILETIME, FILETIME, FILETIME, FILETIME) = (std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed());
            let t_ok = GetProcessTimes(h, &mut c, &mut x, &mut k, &mut u) != 0;
            let mut handles = 0u32;
            GetProcessHandleCount(h, &mut handles);
            CloseHandle(h);
            if !mem_ok {
                return None;
            }
            Some(ProcSample {
                pid,
                rss: m.WorkingSetSize as u64,
                private: m.PagefileUsage as u64,
                cpu_secs: if t_ok { secs(&k) + secs(&u) } else { 0.0 },
                handles: handles as u64,
                threads,
            })
        }
    }

    pub fn machine() -> Machine {
        unsafe {
            let mut s: MEMORYSTATUSEX = std::mem::zeroed();
            s.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            GlobalMemoryStatusEx(&mut s);
            let (mut idle, mut k, mut u): (FILETIME, FILETIME, FILETIME) = (std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed());
            GetSystemTimes(&mut idle, &mut k, &mut u);
            // Kernel time includes idle time.
            let busy = secs(&k) + secs(&u) - secs(&idle);
            let cores = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1);
            Machine {
                total_mem: s.ullTotalPhys,
                free_mem: s.ullAvailPhys,
                page_used: (s.ullTotalPageFile - s.ullAvailPageFile).saturating_sub(s.ullTotalPhys - s.ullAvailPhys),
                busy_secs: busy,
                cores,
            }
        }
    }

    pub fn name(pid: u32) -> String {
        snapshot().into_iter().find(|(p, ..)| *p == pid).map(|(.., n)| n.trim_end_matches(".exe").to_string()).unwrap_or_default()
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::*;
    pub fn parents() -> HashMap<u32, u32> {
        HashMap::new()
    }
    pub fn proc(_pid: u32) -> Option<ProcSample> {
        None
    }
    pub fn machine() -> Machine {
        Machine::default()
    }
    pub fn name(_pid: u32) -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(any(target_os = "linux", windows))]
    fn this_process_can_be_sampled() {
        let me = super::proc(std::process::id()).expect("a sample of this process");
        assert!(me.rss > 0 && me.threads >= 1, "{me:?}");
        let m = super::machine();
        assert!(m.total_mem > 0 && m.free_mem > 0, "{m:?}");
    }
}
