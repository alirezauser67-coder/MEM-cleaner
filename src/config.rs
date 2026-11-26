//! INI based configuration, compatible with the original Mem Reduct keys.
//!
//! The file is edited line-by-line so that section headers, comments and keys
//! written by the original application are preserved when we save changes.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;

use crate::clean::{REDUCT_MASK_DEFAULT, REDUCT_MASK_FREEZES};

pub const DEFAULT_AUTOREDUCT_VAL: u32 = 90;
pub const DEFAULT_AUTOREDUCTINTERVAL_VAL: u32 = 30;
pub const DEFAULT_DANGER_LEVEL: u32 = 90;
pub const DEFAULT_WARNING_LEVEL: u32 = 70;

/// Locate the configuration file exactly like the original application:
/// a `memreduct.ini` next to the executable enables portable mode, otherwise
/// the file lives under `%APPDATA%\Henry++\Mem Reduct`.
pub fn config_path() -> PathBuf {
    let mut portable = current_exe_dir();
    portable.push("memreduct.ini");
    if portable.exists() {
        return portable;
    }

    if let Ok(appdata) = env::var("APPDATA") {
        let mut path = PathBuf::from(appdata);
        path.push("Henry++");
        path.push("Mem Reduct");
        path.push("memreduct.ini");
        return path;
    }

    portable
}

fn current_exe_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

#[derive(Debug, Clone)]
pub struct Config {
    lines: Vec<String>,
    key_line: HashMap<String, usize>,
    path: PathBuf,
    dirty: bool,
}

impl Config {
    /// Load configuration from disk, falling back to built-in defaults.
    pub fn load() -> Self {
        let path = config_path();
        let mut lines = Vec::new();
        let mut key_line = HashMap::new();

        if let Ok(text) = fs::read_to_string(&path) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty()
                    || trimmed.starts_with(';')
                    || trimmed.starts_with('#')
                    || trimmed.starts_with('[')
                {
                    lines.push(line.to_string());
                    continue;
                }
                if let Some((key, _)) = line.split_once('=') {
                    key_line.insert(key.trim().to_ascii_lowercase(), lines.len());
                }
                lines.push(line.to_string());
            }
        }

        Self {
            lines,
            key_line,
            path,
            dirty: false,
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    fn value(&self, key: &str) -> Option<&str> {
        self.key_line
            .get(&key.to_ascii_lowercase())
            .and_then(|&index| self.lines.get(index))
            .and_then(|line| line.split_once('='))
            .map(|(_, value)| value.trim())
    }

    pub fn get_u32(&self, key: &str, default: u32) -> u32 {
        self.value(key).and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    pub fn get_u64(&self, key: &str, default: u64) -> u64 {
        self.value(key).and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    pub fn get_bool(&self, key: &str, default: bool) -> bool {
        match self.value(key) {
            Some(v) => matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
            None => default,
        }
    }

    fn set(&mut self, key: &str, value: &str) {
        let lower = key.to_ascii_lowercase();

        if let Some(&index) = self.key_line.get(&lower) {
            let original_key = self.lines[index]
                .split_once('=')
                .map(|(k, _)| k.trim().to_string())
                .unwrap_or_else(|| key.to_string());
            self.lines[index] = format!("{}={}", original_key, value);
        } else {
            // Insert inside the [memreduct] section when it exists.
            let insert_at = self
                .lines
                .iter()
                .position(|line| line.trim().eq_ignore_ascii_case("[memreduct]"))
                .map(|i| i + 1)
                .unwrap_or(self.lines.len());
            self.lines.insert(insert_at, format!("{}={}", key, value));
            for index in self.key_line.values_mut() {
                if *index >= insert_at {
                    *index += 1;
                }
            }
            self.key_line.insert(lower, insert_at);
        }

        self.dirty = true;
    }

    pub fn set_u32(&mut self, key: &str, value: u32) {
        self.set(key, &value.to_string());
    }

    pub fn set_u64(&mut self, key: &str, value: u64) {
        self.set(key, &value.to_string());
    }

    pub fn set_bool(&mut self, key: &str, value: bool) {
        self.set(key, if value { "1" } else { "0" });
    }

    /// Persist the configuration if anything was changed.
    pub fn save(&mut self) -> std::io::Result<()> {
        if !self.dirty {
            return Ok(());
        }

        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut text = self.lines.join("\r\n");
        text.push_str("\r\n");
        fs::write(&self.path, text.as_bytes())?;
        self.dirty = false;
        Ok(())
    }

    // -- Frequently used convenience accessors -----------------------------

    pub fn auto_value(&self) -> u32 {
        self.get_u32("AutoreductValue", DEFAULT_AUTOREDUCT_VAL).min(100)
    }

    pub fn auto_interval(&self) -> u32 {
        self.get_u32("AutoreductIntervalValue", DEFAULT_AUTOREDUCTINTERVAL_VAL)
            .clamp(1, 1440)
    }

    pub fn auto_enable(&self) -> bool {
        self.get_bool("AutoreductEnable", false)
    }

    pub fn interval_enable(&self) -> bool {
        self.get_bool("AutoreductIntervalEnable", false)
    }

    pub fn last_reduct(&self) -> u64 {
        self.get_u64("StatisticLastReduct", 0)
    }

    pub fn danger_level(&self) -> u32 {
        self.get_u32("TrayLevelDanger", DEFAULT_DANGER_LEVEL).min(100)
    }

    pub fn warning_level(&self) -> u32 {
        self.get_u32("TrayLevelWarning", DEFAULT_WARNING_LEVEL).min(100)
    }

    pub fn reduct_mask(&self) -> u32 {
        let mask = self.get_u32("ReductMask2", REDUCT_MASK_DEFAULT);
        if mask == 0 {
            REDUCT_MASK_DEFAULT
        } else {
            mask
        }
    }

    /// Process names skipped when trimming working sets (WinMemClean style).
    pub fn clean_excludes(&self) -> Vec<String> {
        self.value("CleanExcludeList")
            .unwrap_or("")
            .split([',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }

    pub fn set_clean_excludes(&mut self, list: &[String]) {
        self.set("CleanExcludeList", &list.join(","));
    }

    pub fn auto_standby_enable(&self) -> bool {
        self.get_bool("AutoStandbyEnable", false)
    }

    pub fn auto_standby_threshold_mb(&self) -> u32 {
        self.get_u32("AutoStandbyThresholdMB", 256).clamp(16, 65_536)
    }

    /// Freeze-producing lists are excluded from automatic cleaning unless the
    /// user explicitly allows them (same rule as the original application).
    pub fn effective_auto_mask(&self) -> u32 {
        let mut mask = self.reduct_mask();
        if !self.get_bool("IsAllowStandbyListCleanup", false) {
            mask &= !REDUCT_MASK_FREEZES;
        }
        mask
    }
}
