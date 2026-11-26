//! CPU / process manager data collection and controls.
//!
//! The process table is built from a Toolhelp32 snapshot (the same source used
//! by Task Manager), enriched with `GetProcessTimes` / `GetProcessMemoryInfo`
//! and sampled once per second so CPU percentages are deltas, not raw totals.
//! Process actions mirror the common System Informer / Process Explorer ones:
//! terminate, suspend / resume, priority class and processor affinity.
//!
//! CPU values are normalised by the number of logical processors: 100% means
//! one fully saturated core, so a process using all cores can reach
//! `core_count * 100` percent.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;

use crate::ffi::{
    nt_success, CloseHandle, CreateToolhelp32Snapshot, EmptyWorkingSet, FALSE, FILETIME,
    GetActiveProcessorCount, GetLastError, GetPriorityClass, GetProcessAffinityMask,
    GetProcessHandleCount, GetProcessTimes, GetSystemInfo, GetSystemTimes, GetProcessMemoryInfo,
    INVALID_HANDLE_VALUE, NtQueryInformationProcess, NtQuerySystemInformation, NtResumeProcess,
    NtSuspendProcess, OpenProcess, POWER_THROTTLING_PROCESS_STATE, PROCESSENTRY32W,
    PROCESS_MEMORY_COUNTERS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_SET_QUOTA,
    PROCESS_SUSPEND_RESUME, PROCESS_TERMINATE, PROCESS_VM_READ, Process32FirstW, Process32NextW, ProcessIoPriority,
    ProcessPowerThrottling, SetPriorityClass, SetProcessAffinityMask, SetProcessInformation,
    SYSTEM_INFO, SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION, SystemProcessorPerformanceInformation,
    TerminateProcess, TH32CS_SNAPPROCESS, ALL_PROCESSOR_GROUPS,
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
    IDLE_PRIORITY_CLASS, IO_PRIORITY_LOW, IO_PRIORITY_NORMAL, NORMAL_PRIORITY_CLASS,
    REALTIME_PRIORITY_CLASS,
};
use crate::util::clock_string;

/// One row of the process table.
#[derive(Debug, Clone, Default)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent_pid: u32,
    pub name: String,
    pub cpu: f64,
    pub working_set_mb: f64,
    pub private_mb: f64,
    pub threads: u32,
    pub handles: u32,
    pub priority: u32,
    pub affinity: usize,
}

#[derive(Debug, Clone, Default)]
pub struct CpuSnapshot {
    /// Total system utilisation (0-100, across all cores).
    pub total: f64,
    /// Per-logical-processor utilisation (0-100).
    pub core_loads: Vec<f64>,
    pub core_count: usize,
    pub processes: Vec<ProcessInfo>,
    pub updated: String,
}

/// Priority classes offered in the process context menu.
pub const PRIORITY_CLASSES: &[(&str, u32)] = &[
    ("Idle", IDLE_PRIORITY_CLASS),
    ("Below normal", BELOW_NORMAL_PRIORITY_CLASS),
    ("Normal", NORMAL_PRIORITY_CLASS),
    ("Above normal", ABOVE_NORMAL_PRIORITY_CLASS),
    ("High", HIGH_PRIORITY_CLASS),
    ("Realtime", REALTIME_PRIORITY_CLASS),
];

pub fn priority_name(class: u32) -> &'static str {
    PRIORITY_CLASSES
        .iter()
        .find(|(_, value)| *value == class)
        .map(|(name, _)| *name)
        .unwrap_or("Unknown")
}

fn wide_string(value: &[u16]) -> String {
    let len = value.iter().position(|&c| c == 0).unwrap_or(value.len());
    String::from_utf16_lossy(&value[..len])
}

fn logical_processors() -> usize {
    unsafe {
        let count = GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) as usize;
        if count > 0 {
            return count;
        }
        let mut info = SYSTEM_INFO::default();
        GetSystemInfo(&mut info);
        info.dwNumberOfProcessors.max(1) as usize
    }
}

/// Everything read from a single process while its handle is open.
#[derive(Default)]
struct RawProcess {
    pid: u32,
    parent_pid: u32,
    name: String,
    threads: u32,
    cpu_ticks: u64,
    working_set: usize,
    private_bytes: usize,
    handles: u32,
    priority: u32,
    affinity: usize,
}

fn read_process(entry: &PROCESSENTRY32W) -> RawProcess {
    let pid = entry.th32ProcessID;
    let mut raw = RawProcess {
        pid,
        parent_pid: entry.th32ParentProcessID,
        name: wide_string(&entry.szExeFile),
        threads: entry.cntThreads,
        ..Default::default()
    };

    unsafe {
        // Protected processes deny PROCESS_QUERY_INFORMATION; the limited
        // access level still allows times, counters and priority queries.
        let mut handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, FALSE, pid);
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
        }
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            return raw;
        }

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if GetProcessTimes(
            handle,
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        ) != 0
        {
            raw.cpu_ticks = kernel.as_u64() + user.as_u64();
        }

        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(
            handle,
            &mut counters,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ) != 0
        {
            raw.working_set = counters.WorkingSetSize;
            raw.private_bytes = counters.PagefileUsage;
        }

        let mut handles = 0u32;
        if GetProcessHandleCount(handle, &mut handles) != 0 {
            raw.handles = handles;
        }

        raw.priority = GetPriorityClass(handle);

        let mut process_mask = 0usize;
        let mut system_mask = 0usize;
        if GetProcessAffinityMask(handle, &mut process_mask, &mut system_mask) != 0 {
            raw.affinity = process_mask;
        }

        CloseHandle(handle);
    }

    raw
}

fn enumerate_processes() -> Vec<RawProcess> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE || snapshot == 0 {
            return Vec::new();
        }

        let mut result = Vec::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                result.push(read_process(&entry));
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        result
    }
}

fn system_times() -> (u64, u64) {
    unsafe {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if GetSystemTimes(&mut idle, &mut kernel, &mut user) == 0 {
            return (0, 0);
        }
        // Kernel time already includes idle time.
        (idle.as_u64(), kernel.as_u64() + user.as_u64())
    }
}

/// Per-core utilisation from `SystemProcessorPerformanceInformation`.
fn per_core_loads(
    primed: bool,
    previous_total: &[i64],
    previous_idle: &[i64],
) -> (Vec<f64>, Vec<i64>, Vec<i64>) {
    const MAX_PROCESSORS: usize = 128;
    const STATUS_INFO_LENGTH_MISMATCH: u32 = 0xC000_0004;
    let entry_size = size_of::<SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION>();
    let mut entries = vec![SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION::default(); MAX_PROCESSORS];
    let mut returned = 0u32;
    let mut status = unsafe {
        NtQuerySystemInformation(
            SystemProcessorPerformanceInformation,
            entries.as_mut_ptr() as *mut c_void,
            (entry_size * MAX_PROCESSORS) as u32,
            &mut returned,
        )
    };
    // This information class requires the buffer to match the exact array
    // length; retry with the size the kernel reported.
    if status as u32 == STATUS_INFO_LENGTH_MISMATCH && returned > 0 {
        entries = vec![
            SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION::default();
            (returned as usize + entry_size - 1) / entry_size
        ];
        status = unsafe {
            NtQuerySystemInformation(
                SystemProcessorPerformanceInformation,
                entries.as_mut_ptr() as *mut c_void,
                returned,
                &mut returned,
            )
        };
    }
    if !nt_success(status) {
        return (Vec::new(), previous_total.to_vec(), previous_idle.to_vec());
    }

    let count = (returned as usize / size_of::<SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION>())
        .min(MAX_PROCESSORS);
    let mut loads = Vec::with_capacity(count);
    let mut totals = Vec::with_capacity(count);
    let mut idles = Vec::with_capacity(count);
    for (index, entry) in entries.iter().take(count).enumerate() {
        let idle = entry.IdleTime;
        let total = entry.IdleTime + entry.KernelTime + entry.UserTime;
        let load = if primed
            && index < previous_total.len()
            && index < previous_idle.len()
        {
            let total_delta = total.saturating_sub(previous_total[index]);
            let idle_delta = idle.saturating_sub(previous_idle[index]);
            if total_delta > 0 {
                let busy = total_delta.saturating_sub(idle_delta);
                (busy as f64 / total_delta as f64 * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            }
        } else {
            0.0
        };
        loads.push(load);
        totals.push(total);
        idles.push(idle);
    }
    (loads, totals, idles)
}

/// Stateful sampler. The first call primes the counters and returns zero CPU
/// values; subsequent calls report real utilisation.
pub struct CpuCollector {
    previous: HashMap<u32, u64>,
    previous_system: u64,
    previous_idle: u64,
    previous_core_total: Vec<i64>,
    previous_core_idle: Vec<i64>,
    primed: bool,
    core_count: usize,
}

impl Default for CpuCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuCollector {
    pub fn new() -> Self {
        Self {
            previous: HashMap::new(),
            previous_system: 0,
            previous_idle: 0,
            previous_core_total: Vec::new(),
            previous_core_idle: Vec::new(),
            primed: false,
            core_count: logical_processors(),
        }
    }

    pub fn collect(&mut self) -> CpuSnapshot {
        let (idle, system) = system_times();
        let system_delta = system.saturating_sub(self.previous_system);
        let idle_delta = idle.saturating_sub(self.previous_idle);
        let total = if self.primed && system_delta > 0 {
            let busy = system_delta.saturating_sub(idle_delta);
            (busy as f64 / system_delta as f64 * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let (core_loads, core_totals, core_idles) =
            per_core_loads(self.primed, &self.previous_core_total, &self.previous_core_idle);

        let mut next = HashMap::new();
        let mut processes = Vec::new();
        for raw in enumerate_processes() {
            next.insert(raw.pid, raw.cpu_ticks);
            let ticks = if self.primed {
                let before = self.previous.get(&raw.pid).copied().unwrap_or(raw.cpu_ticks);
                raw.cpu_ticks.saturating_sub(before)
            } else {
                0
            };
            let cpu = if self.primed && system_delta > 0 {
                (ticks as f64 / system_delta as f64 * 100.0 / self.core_count as f64)
                    .clamp(0.0, 100.0)
            } else {
                0.0
            };

            processes.push(ProcessInfo {
                pid: raw.pid,
                parent_pid: raw.parent_pid,
                name: raw.name,
                cpu,
                working_set_mb: raw.working_set as f64 / (1024.0 * 1024.0),
                private_mb: raw.private_bytes as f64 / (1024.0 * 1024.0),
                threads: raw.threads,
                handles: raw.handles,
                priority: raw.priority,
                affinity: raw.affinity,
            });
        }

        self.previous = next;
        self.previous_system = system;
        self.previous_idle = idle;
        self.previous_core_total = core_totals;
        self.previous_core_idle = core_idles;
        self.primed = true;

        CpuSnapshot {
            total,
            core_loads,
            core_count: self.core_count,
            processes,
            updated: clock_string(),
        }
    }
}

fn last_error(operation: &str) -> String {
    format!("{} failed (Win32 error {})", operation, unsafe { GetLastError() })
}

fn open_for(pid: u32, access: u32, operation: &str) -> Result<isize, String> {
    let handle = unsafe { OpenProcess(access, FALSE, pid) };
    if handle == 0 || handle == INVALID_HANDLE_VALUE {
        Err(last_error(operation))
    } else {
        Ok(handle)
    }
}

/// Exact changes to apply in an efficiency-mode operation. `set_*` controls
/// whether a value is touched at all; `*_on` is the desired value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EfficiencyConfig {
    pub set_power: bool,
    pub power_on: bool,
    pub set_io: bool,
    pub io_low: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EfficiencyState {
    pub power_throttled: bool,
    pub io_priority: u32,
    pub available: bool,
}

pub fn io_priority_name(hint: u32) -> &'static str {
    match hint {
        0 => "Very low",
        1 => "Low",
        2 => "Normal",
        3 => "High",
        4 => "Critical",
        _ => "Unknown",
    }
}

/// Read the current power-throttling / I/O-priority values for the preview dialog.
pub fn query_efficiency(pid: u32) -> Option<EfficiencyState> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            return None;
        }

        let mut state = POWER_THROTTLING_PROCESS_STATE::default();
        let mut returned = 0u32;
        let power_ok = nt_success(NtQueryInformationProcess(
            handle,
            ProcessPowerThrottling,
            &mut state as *mut _ as *mut c_void,
            size_of::<POWER_THROTTLING_PROCESS_STATE>() as u32,
            &mut returned,
        ));

        let mut hint = IO_PRIORITY_NORMAL;
        let io_ok = nt_success(NtQueryInformationProcess(
            handle,
            ProcessIoPriority,
            &mut hint as *mut _ as *mut c_void,
            size_of::<u32>() as u32,
            &mut returned,
        ));
        CloseHandle(handle);

        if !power_ok && !io_ok {
            return None;
        }
        Some(EfficiencyState {
            power_throttled: power_ok && state.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0,
            io_priority: if io_ok { hint } else { IO_PRIORITY_NORMAL },
            available: true,
        })
    }
}

/// Apply the selected efficiency changes. Both calls are in-process syscalls,
/// but they still run on a worker thread so the UI cannot be delayed.
pub fn apply_efficiency(pid: u32, config: EfficiencyConfig) -> Result<String, String> {
    let handle = open_for(pid, PROCESS_SET_INFORMATION, "OpenProcess")?;
    let mut applied: Vec<String> = Vec::new();
    let mut failure: Option<String> = None;

    unsafe {
        if config.set_power {
            let mut state = POWER_THROTTLING_PROCESS_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                StateMask: if config.power_on {
                    PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                } else {
                    0
                },
            };
            let ok = SetProcessInformation(
                handle,
                ProcessPowerThrottling,
                &mut state as *mut _ as *mut c_void,
                size_of::<POWER_THROTTLING_PROCESS_STATE>() as u32,
            ) != 0;
            if ok {
                applied.push(format!(
                    "CPU boost {}",
                    if config.power_on { "limited" } else { "restored" }
                ));
            } else {
                failure = Some(last_error("SetProcessInformation(power throttling)"));
            }
        }

        if config.set_io {
            let mut hint = if config.io_low { IO_PRIORITY_LOW } else { IO_PRIORITY_NORMAL };
            let ok = SetProcessInformation(
                handle,
                ProcessIoPriority,
                &mut hint as *mut _ as *mut c_void,
                size_of::<u32>() as u32,
            ) != 0;
            if ok {
                applied.push(format!(
                    "I/O priority {}",
                    io_priority_name(hint).to_ascii_lowercase()
                ));
            } else {
                failure = Some(last_error("SetProcessInformation(I/O priority)"));
            }
        }
        CloseHandle(handle);
    }

    match failure {
        Some(error) if applied.is_empty() => Err(error),
        Some(error) => Ok(format!("{}; {}", applied.join(", "), error)),
        None => Ok(applied.join(", ")),
    }
}

/// Terminate a process (without building a process tree like `taskkill /T`).
pub fn terminate(pid: u32) -> Result<(), String> {
    unsafe {
        let handle = open_for(pid, PROCESS_TERMINATE, "OpenProcess")?;
        let ok = TerminateProcess(handle, 1) != 0;
        let error = if ok { 0 } else { GetLastError() };
        CloseHandle(handle);
        if ok {
            Ok(())
        } else {
            Err(format!("TerminateProcess failed (Win32 error {})", error))
        }
    }
}

pub fn suspend(pid: u32) -> Result<(), String> {
    unsafe {
        let handle = open_for(pid, PROCESS_SUSPEND_RESUME, "OpenProcess")?;
        let status = NtSuspendProcess(handle);
        CloseHandle(handle);
        if nt_success(status) {
            Ok(())
        } else {
            Err(format!("NtSuspendProcess failed (NTSTATUS 0x{:08X})", status as u32))
        }
    }
}

pub fn resume(pid: u32) -> Result<(), String> {
    unsafe {
        let handle = open_for(pid, PROCESS_SUSPEND_RESUME, "OpenProcess")?;
        let status = NtResumeProcess(handle);
        CloseHandle(handle);
        if nt_success(status) {
            Ok(())
        } else {
            Err(format!("NtResumeProcess failed (NTSTATUS 0x{:08X})", status as u32))
        }
    }
}

pub fn set_priority(pid: u32, class: u32) -> Result<(), String> {
    unsafe {
        let handle = open_for(pid, PROCESS_SET_INFORMATION, "OpenProcess")?;
        let ok = SetPriorityClass(handle, class) != 0;
        let error = if ok { 0 } else { GetLastError() };
        CloseHandle(handle);
        if ok {
            Ok(())
        } else {
            Err(format!("SetPriorityClass failed (Win32 error {})", error))
        }
    }
}

pub fn set_affinity(pid: u32, mask: usize) -> Result<(), String> {
    if mask == 0 {
        return Err("At least one processor must remain enabled".to_string());
    }
    unsafe {
        let handle = open_for(pid, PROCESS_SET_INFORMATION, "OpenProcess")?;
        let ok = SetProcessAffinityMask(handle, mask) != 0;
        let error = if ok { 0 } else { GetLastError() };
        CloseHandle(handle);
        if ok {
            Ok(())
        } else {
            Err(format!("SetProcessAffinityMask failed (Win32 error {})", error))
        }
    }
}

/// Lightweight (pid, name) enumeration without opening any process handles.
pub fn enumerate_names() -> Vec<(u32, String)> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE || snapshot == 0 {
            return Vec::new();
        }
        let mut result = Vec::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                result.push((entry.th32ProcessID, wide_string(&entry.szExeFile)));
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        result
    }
}

/// Trim one process working set (`EmptyWorkingSet`), WinMemClean style.
pub fn trim_working_set(pid: u32) -> Result<(), String> {
    unsafe {
        let handle = open_for(
            pid,
            PROCESS_SET_QUOTA | PROCESS_QUERY_INFORMATION,
            "OpenProcess",
        )?;
        let ok = EmptyWorkingSet(handle) != 0;
        let error = if ok { 0 } else { GetLastError() };
        CloseHandle(handle);
        if ok {
            Ok(())
        } else {
            Err(format!("EmptyWorkingSet failed (Win32 error {})", error))
        }
    }
}

/// Build a bitmask containing every logical processor supported by `usize`.
pub fn all_cores_mask(core_count: usize) -> usize {
    let bits = core_count.min(usize::BITS as usize);
    if bits == usize::BITS as usize {
        usize::MAX
    } else {
        (1usize << bits) - 1
    }
}
