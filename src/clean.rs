//! Core memory cleaning logic - a direct port of `_app_memoryclean`.

use std::ffi::c_void;

use crate::ffi::{
    nt_success, AdjustTokenPrivileges, CloseHandle, CreateFileW, FlushFileBuffers, GetLastError,
    GetLogicalDrives, GetTokenInformation, LookupPrivilegeValueW, NtSetSystemInformation,
    OpenProcessToken, RtlGetVersion, TokenElevation, FALSE, FILE_ATTRIBUTE_NORMAL, FILE_READ_ATTRIBUTES,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_FLAG_WRITE_THROUGH, GENERIC_WRITE,
    INVALID_HANDLE_VALUE, LUID, LUID_AND_ATTRIBUTES,
    MEMORY_COMBINE_INFORMATION_EX, OPEN_EXISTING, RTL_OSVERSIONINFOW, SE_PRIVILEGE_ENABLED,
    ShellExecuteW, SW_SHOWNORMAL,
    SYSTEM_FILECACHE_INFORMATION, SystemCombinePhysicalMemoryInformation,
    SystemFileCacheInformationEx, SystemMemoryListInformation, SystemRegistryReconciliationInformation,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    MemoryEmptyWorkingSets, MemoryFlushModifiedList, MemoryPurgeLowPriorityStandbyList,
    MemoryPurgeStandbyList,
};
use crate::cpu;
use crate::memory::{get_memory_info, MemoryInfo};
use crate::util::{format_bytes, to_wide};

// ---------------------------------------------------------------------------
// Cleaning masks (identical values to main.h)
// ---------------------------------------------------------------------------

pub const REDUCT_WORKINGSET: u32 = 0x01;
pub const REDUCT_SYSTEMFILECACHE: u32 = 0x02;
pub const REDUCT_STANDBYPRIORITY0LIST: u32 = 0x04;
pub const REDUCT_STANDBYLIST: u32 = 0x08;
pub const REDUCT_MODIFIEDLIST: u32 = 0x10;
pub const REDUCT_COMBINEMEMORYLISTS: u32 = 0x20;
pub const REDUCT_REGISTRYCACHE: u32 = 0x40;
pub const REDUCT_MODIFIEDFILECACHE: u32 = 0x80;

pub const REDUCT_MASK_ALL: u32 = 0xFF;
pub const REDUCT_MASK_DEFAULT: u32 = REDUCT_WORKINGSET
    | REDUCT_SYSTEMFILECACHE
    | REDUCT_STANDBYPRIORITY0LIST
    | REDUCT_REGISTRYCACHE
    | REDUCT_COMBINEMEMORYLISTS
    | REDUCT_MODIFIEDFILECACHE;
pub const REDUCT_MASK_FREEZES: u32 = REDUCT_STANDBYLIST | REDUCT_MODIFIEDLIST;

/// A single completed cleaning operation with its NTSTATUS.
#[derive(Debug, Clone)]
pub struct CleanStep {
    pub name: &'static str,
    pub status: i32,
}

impl CleanStep {
    pub fn ok(&self) -> bool {
        nt_success(self.status)
    }
}

#[derive(Debug, Clone)]
pub struct CleanResult {
    pub mask: u32,
    pub source: CleanSource,
    pub before: u64,
    pub after: u64,
    pub freed: u64,
    pub steps: Vec<CleanStep>,
    pub memory: MemoryInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanSource {
    Auto,
    Manual,
    Hotkey,
    Cmdline,
}

impl CleanSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Cleanup (Auto)",
            Self::Manual => "Cleanup (Manual)",
            Self::Hotkey => "Cleanup (Hotkey)",
            Self::Cmdline => "Cleanup (Command-line)",
        }
    }
}

/// Return the human readable names of all regions selected by `mask`.
pub fn mask_names(mask: u32) -> Vec<&'static str> {
    let mut names = Vec::new();
    if mask & REDUCT_WORKINGSET != 0 {
        names.push("Working set");
    }
    if mask & REDUCT_SYSTEMFILECACHE != 0 {
        names.push("System file cache");
    }
    if mask & REDUCT_MODIFIEDFILECACHE != 0 {
        names.push("Modified file cache");
    }
    if mask & REDUCT_MODIFIEDLIST != 0 {
        names.push("Modified page list");
    }
    if mask & REDUCT_STANDBYLIST != 0 {
        names.push("Standby list");
    }
    if mask & REDUCT_STANDBYPRIORITY0LIST != 0 {
        names.push("Standby list (priority 0)");
    }
    if mask & REDUCT_REGISTRYCACHE != 0 {
        names.push("Registry cache (win8.1+)");
    }
    if mask & REDUCT_COMBINEMEMORYLISTS != 0 {
        names.push("Combine memory lists (win10+)");
    }
    names
}

// ---------------------------------------------------------------------------
// Privileges / elevation / version helpers
// ---------------------------------------------------------------------------

/// Enable a privilege in the current process token.
fn set_privilege(name: &str, enable: bool) -> bool {
    unsafe {
        let mut token = 0;
        if OpenProcessToken(
            crate::ffi::GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return false;
        }

        let mut luid = LUID::default();
        let wide = to_wide(name);
        if LookupPrivilegeValueW(std::ptr::null(), wide.as_ptr(), &mut luid) == 0 {
            CloseHandle(token);
            return false;
        }

        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: if enable { SE_PRIVILEGE_ENABLED } else { 0 },
            }],
        };

        let ok = AdjustTokenPrivileges(
            token,
            FALSE,
            &privileges,
            std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ) != 0
            && GetLastError() == 0;

        CloseHandle(token);
        ok
    }
}

/// Enable the two privileges required by the Native API calls.
pub fn enable_privileges() {
    set_privilege("SeProfileSingleProcessPrivilege", true);
    set_privilege("SeIncreaseQuotaPrivilege", true);
}

/// Check whether the process runs with an elevated (administrator) token.
pub fn is_elevated() -> bool {
    unsafe {
        let mut token = 0;
        if OpenProcessToken(crate::ffi::GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }

        let mut elevation: u32 = 0;
        let mut length = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut c_void,
            std::mem::size_of::<u32>() as u32,
            &mut length,
        ) != 0;
        CloseHandle(token);
        ok && elevation != 0
    }
}

/// Ensure the GUI runs elevated. When it does not, relaunch it through the
/// UAC "runas" verb immediately - no extra confirmation dialog in the app.
/// Only Windows' own UAC prompt is shown.
pub fn require_admin() -> bool {
    if is_elevated() {
        return true;
    }

    if let Ok(exe) = std::env::current_exe() {
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        let operation = to_wide("runas");
        let file = to_wide(&exe.to_string_lossy());
        let parameters = to_wide(&arguments.join(" "));
        unsafe {
            ShellExecuteW(
                0,
                operation.as_ptr(),
                file.as_ptr(),
                if arguments.is_empty() {
                    std::ptr::null()
                } else {
                    parameters.as_ptr()
                },
                std::ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    false
}

/// (major, minor, build) from `RtlGetVersion`, bypassing the manifest shim.
pub fn os_version() -> (u32, u32, u32) {
    unsafe {
        let mut version = RTL_OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<RTL_OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        if nt_success(RtlGetVersion(&mut version)) {
            (version.dwMajorVersion, version.dwMinorVersion, version.dwBuildNumber)
        } else {
            (6, 1, 7601)
        }
    }
}

pub fn is_win8_1_plus() -> bool {
    let (major, minor, _) = os_version();
    major > 6 || (major == 6 && minor >= 3)
}

pub fn is_win10_plus() -> bool {
    os_version().0 >= 10
}

// ---------------------------------------------------------------------------
// Volume (modified file cache) flushing
// ---------------------------------------------------------------------------

/// Flush the file-system caches of every mounted drive.  This is equivalent
/// to the mount-manager walk performed by `_app_flushvolumecache`.
pub fn flush_volume_cache() -> i32 {
    unsafe {
        let drives = GetLogicalDrives();
        let mut last_status = 0;

        for i in 0..26u32 {
            if drives & (1 << i) == 0 {
                continue;
            }

            let letter = (b'A' + i as u8) as char;
            let path = to_wide(&format!("\\\\.\\{}:\\", letter));
            let handle = CreateFileW(
                path.as_ptr(),
                GENERIC_WRITE | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_WRITE_THROUGH,
                0,
            );

            if handle != INVALID_HANDLE_VALUE {
                if FlushFileBuffers(handle) == 0 {
                    last_status = GetLastError() as i32;
                }
                CloseHandle(handle);
            }
        }

        last_status
    }
}

// ---------------------------------------------------------------------------
// The cleaning routine itself
// ---------------------------------------------------------------------------

/// Perform the selected cleaning operations and return detailed results.
pub fn clean_memory(mask: u32, source: CleanSource, excludes: &[String]) -> CleanResult {
    enable_privileges();

    let before = get_memory_info().used_bytes;
    let mut steps: Vec<CleanStep> = Vec::new();

    unsafe {
        // Working set (vista+). With exclusions, trim each process
        // individually instead of emptying every working set at once.
        if mask & REDUCT_WORKINGSET != 0 {
            if excludes.is_empty() {
                let mut command: i32 = MemoryEmptyWorkingSets;
                let status = NtSetSystemInformation(
                    SystemMemoryListInformation,
                    &mut command as *mut _ as *mut c_void,
                    std::mem::size_of::<i32>() as u32,
                );
                steps.push(CleanStep {
                    name: "MemoryEmptyWorkingSets",
                    status,
                });
            } else {
                let mut trimmed = 0usize;
                for (pid, name) in cpu::enumerate_names() {
                    if excludes.iter().any(|ex| ex.eq_ignore_ascii_case(&name)) {
                        continue;
                    }
                    if cpu::trim_working_set(pid).is_ok() {
                        trimmed += 1;
                    }
                }
                steps.push(CleanStep {
                    name: "EmptyWorkingSet (per-process)",
                    status: if trimmed > 0 { 0 } else { -1 },
                });
            }
        }

        // System file cache
        if mask & REDUCT_SYSTEMFILECACHE != 0 {
            let mut cache = SYSTEM_FILECACHE_INFORMATION::default();
            cache.MinimumWorkingSet = usize::MAX; // MAXSIZE_T
            cache.MaximumWorkingSet = usize::MAX;
            let status = NtSetSystemInformation(
                SystemFileCacheInformationEx,
                &mut cache as *mut _ as *mut c_void,
                std::mem::size_of::<SYSTEM_FILECACHE_INFORMATION>() as u32,
            );
            steps.push(CleanStep {
                name: "SystemFileCacheInformationEx",
                status,
            });
        }

        // Modified file cache (volume cache)
        if mask & REDUCT_MODIFIEDFILECACHE != 0 {
            let status = flush_volume_cache();
            steps.push(CleanStep {
                name: "FlushVolumeCache",
                status,
            });
        }

        // Modified page list (vista+)
        if mask & REDUCT_MODIFIEDLIST != 0 {
            let mut command: i32 = MemoryFlushModifiedList;
            let status = NtSetSystemInformation(
                SystemMemoryListInformation,
                &mut command as *mut _ as *mut c_void,
                std::mem::size_of::<i32>() as u32,
            );
            steps.push(CleanStep {
                name: "MemoryFlushModifiedList",
                status,
            });
        }

        // Standby list (vista+)
        if mask & REDUCT_STANDBYLIST != 0 {
            let mut command: i32 = MemoryPurgeStandbyList;
            let status = NtSetSystemInformation(
                SystemMemoryListInformation,
                &mut command as *mut _ as *mut c_void,
                std::mem::size_of::<i32>() as u32,
            );
            steps.push(CleanStep {
                name: "MemoryPurgeStandbyList",
                status,
            });
        }

        // Standby priority-0 list (vista+)
        if mask & REDUCT_STANDBYPRIORITY0LIST != 0 {
            let mut command: i32 = MemoryPurgeLowPriorityStandbyList;
            let status = NtSetSystemInformation(
                SystemMemoryListInformation,
                &mut command as *mut _ as *mut c_void,
                std::mem::size_of::<i32>() as u32,
            );
            steps.push(CleanStep {
                name: "MemoryPurgeLowPriorityStandbyList",
                status,
            });
        }

        // Flush registry cache (win8.1+)
        if is_win8_1_plus() && mask & REDUCT_REGISTRYCACHE != 0 {
            let status = NtSetSystemInformation(
                SystemRegistryReconciliationInformation,
                std::ptr::null_mut(),
                0,
            );
            steps.push(CleanStep {
                name: "SystemRegistryReconciliationInformation",
                status,
            });
        }

        // Combine memory lists (win10+)
        if is_win10_plus() && mask & REDUCT_COMBINEMEMORYLISTS != 0 {
            let mut combine = MEMORY_COMBINE_INFORMATION_EX::default();
            let status = NtSetSystemInformation(
                SystemCombinePhysicalMemoryInformation,
                &mut combine as *mut _ as *mut c_void,
                std::mem::size_of::<MEMORY_COMBINE_INFORMATION_EX>() as u32,
            );
            steps.push(CleanStep {
                name: "SystemCombinePhysicalMemoryInformation",
                status,
            });
        }
    }

    let after = get_memory_info().used_bytes;
    let freed = if after < before { before - after } else { 0 };

    CleanResult {
        mask,
        source,
        before,
        after,
        freed,
        steps,
        memory: get_memory_info(),
    }
}

impl CleanResult {
    /// A short summary line suitable for a console or a tray balloon.
    pub fn summary(&self) -> String {
        format!("Cleaned {}", format_bytes(self.freed))
    }
}
