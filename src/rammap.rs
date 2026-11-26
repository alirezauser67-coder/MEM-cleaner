//! RAMMap-style view of the Windows memory lists.
//!
//! `SystemMemoryListInformation` exposes the page counts behind the standby,
//! modified, zeroed and free lists - the same data RAMMap displays.  The purge
//! buttons reuse the Native API calls in `clean` instead of inventing new ones.

use std::ffi::c_void;
use std::mem::size_of;

use crate::clean::{clean_memory, enable_privileges, CleanResult, CleanSource};
use crate::ffi::{
    nt_success, GetSystemInfo, NtQuerySystemInformation, SYSTEM_INFO,
    SYSTEM_MEMORY_LIST_INFORMATION, SystemMemoryListInformation,
};
use crate::util::clock_string;

const MB: f64 = 1024.0 * 1024.0;

#[derive(Debug, Clone, Default)]
pub struct RamSnapshot {
    pub page_size: u64,
    pub available: bool,
    pub zeroed: u64,
    pub free: u64,
    pub modified: u64,
    pub modified_no_write: u64,
    pub modified_pagefile: u64,
    pub bad: u64,
    /// Standby pages grouped by priority, 0 (lowest) through 7 (highest).
    pub standby_priority: [u64; 8],
    /// Repurposed pages grouped by priority.
    pub repurposed_priority: [u64; 8],
    pub updated: String,
}

impl RamSnapshot {
    pub fn standby(&self) -> u64 {
        self.standby_priority.iter().sum()
    }

    pub fn repurposed(&self) -> u64 {
        self.repurposed_priority.iter().sum()
    }

    pub fn bytes(&self, pages: u64) -> f64 {
        pages as f64 * self.page_size as f64 / MB
    }
}

/// Read one snapshot of the memory lists. Safe to call on a worker thread.
pub fn collect() -> RamSnapshot {
    let page_size = unsafe {
        let mut info = SYSTEM_INFO::default();
        GetSystemInfo(&mut info);
        info.dwPageSize.max(1) as u64
    };

    enable_privileges();

    let mut lists = SYSTEM_MEMORY_LIST_INFORMATION::default();
    let size = size_of::<SYSTEM_MEMORY_LIST_INFORMATION>() as u32;
    let status = unsafe {
        NtQuerySystemInformation(
            SystemMemoryListInformation,
            &mut lists as *mut _ as *mut c_void,
            size,
            std::ptr::null_mut(),
        )
    };

    if !nt_success(status) {
        return RamSnapshot {
            page_size,
            available: false,
            updated: clock_string(),
            ..Default::default()
        };
    }

    RamSnapshot {
        page_size,
        available: true,
        zeroed: lists.ZeroPageCount as u64,
        free: lists.FreePageCount as u64,
        modified: lists.ModifiedPageCount as u64,
        modified_no_write: lists.ModifiedNoWritePageCount as u64,
        modified_pagefile: lists.ModifiedPageCountPageFile as u64,
        bad: lists.BadPageCount as u64,
        standby_priority: lists.PageCountByPriority.map(|v| v as u64),
        repurposed_priority: lists.RepurposedPagesByPriority.map(|v| v as u64),
        updated: clock_string(),
    }
}

/// Execute a single RAMMap-style purge through the normal cleaning pipeline.
pub fn purge(mask: u32) -> CleanResult {
    clean_memory(mask, CleanSource::Manual, &[])
}

/// Map a CLI target name to a single cleaning mask.
pub fn mask_for(target: &str) -> Option<u32> {
    match target.to_ascii_lowercase().as_str() {
        "working" | "workingsets" => Some(crate::clean::REDUCT_WORKINGSET),
        "modified" | "modifiedlist" => Some(crate::clean::REDUCT_MODIFIEDLIST),
        "standby" => Some(crate::clean::REDUCT_STANDBYLIST),
        "low" | "lowpriority" => Some(crate::clean::REDUCT_STANDBYPRIORITY0LIST),
        "cache" | "filecache" => Some(crate::clean::REDUCT_SYSTEMFILECACHE),
        "volume" | "volumecache" => Some(crate::clean::REDUCT_MODIFIEDFILECACHE),
        "all" => Some(crate::clean::REDUCT_MASK_ALL),
        _ => None,
    }
}

/// Human-readable labels for the purge buttons in the RAMMap panel.
pub const PURGE_ACTIONS: &[(&str, &str, u32)] = &[
    ("Empty working sets", "Empty the working set of every process", crate::clean::REDUCT_WORKINGSET),
    ("Flush modified list", "Write dirty pages back to disk", crate::clean::REDUCT_MODIFIEDLIST),
    ("Purge standby list", "Drop all cached file pages (may cause freezes)", crate::clean::REDUCT_STANDBYLIST),
    ("Purge low-priority standby", "Drop only priority-0 cached pages", crate::clean::REDUCT_STANDBYPRIORITY0LIST),
    ("Flush system file cache", "Trim the system file cache working set", crate::clean::REDUCT_SYSTEMFILECACHE),
    ("Flush volume cache", "Flush file-system caches on all drives", crate::clean::REDUCT_MODIFIEDFILECACHE),
];
