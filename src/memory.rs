//! Physical memory and system-cache accounting.

use crate::ffi::{
    nt_success, GlobalMemoryStatusEx, NtQuerySystemInformation, MEMORYSTATUSEX,
    SYSTEM_FILECACHE_INFORMATION, SystemFileCacheInformation,
};

#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryInfo {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub percent: f64,
    pub cache_total: u64,
    pub cache_current: u64,
    pub cache_percent: f64,
    pub total_pagefile: u64,
    pub avail_pagefile: u64,
}

/// Read physical memory information.
///
/// `GlobalMemoryStatusEx` is the documented equivalent of the Native API
/// queries (`SystemBasicInformation` + `SystemPerformanceInformation`) used by
/// the original program.  The system cache is still queried through
/// `NtQuerySystemInformation(SystemFileCacheInformation)` to match its output.
pub fn get_memory_info() -> MemoryInfo {
    let mut info = MemoryInfo::default();

    unsafe {
        let mut status = MEMORYSTATUSEX::default();
        status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;

        if GlobalMemoryStatusEx(&mut status) != 0 {
            info.total_bytes = status.ullTotalPhys;
            info.free_bytes = status.ullAvailPhys;
            info.used_bytes = status.ullTotalPhys.saturating_sub(status.ullAvailPhys);
            info.total_pagefile = status.ullTotalPageFile;
            info.avail_pagefile = status.ullAvailPageFile;
            if info.total_bytes > 0 {
                info.percent = info.used_bytes as f64 / info.total_bytes as f64 * 100.0;
            }
        }

        let mut cache = SYSTEM_FILECACHE_INFORMATION::default();
        let size = std::mem::size_of::<SYSTEM_FILECACHE_INFORMATION>() as u32;
        if nt_success(NtQuerySystemInformation(
            SystemFileCacheInformation,
            &mut cache as *mut _ as *mut std::ffi::c_void,
            size,
            std::ptr::null_mut(),
        )) {
            info.cache_total = cache.PeakSize as u64;
            info.cache_current = cache.CurrentSize as u64;
            if info.cache_total > 0 {
                info.cache_percent = info.cache_current as f64 / info.cache_total as f64 * 100.0;
            }
        }
    }

    info
}
