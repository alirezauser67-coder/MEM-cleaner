//! GPU monitoring data collection.
//!
//! Mirrors the behaviour of `script.py`: NVIDIA statistics come from
//! `nvidia-smi`, while per-process VRAM and GPU load are read from the Windows
//! performance counters (`\\GPU Process Memory(*)` and `\\GPU Engine(*)`).
//! Everything runs on a worker thread so the UI never blocks.

use std::collections::HashMap;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default)]
pub struct GpuStats {
    pub name: String,
    pub used_mb: f64,
    pub total_mb: f64,
    pub load: f64,
    pub temp: f64,
    pub power: f64,
    pub power_limit: f64,
    pub fan: f64,
    pub clock: f64,
    pub mem_clock: f64,
    pub available: bool,
}

#[derive(Debug, Clone, Default)]
pub struct GpuProcess {
    pub pid: u32,
    pub name: String,
    pub vram_mb: f64,
    pub gpu: f64,
}

#[derive(Debug, Clone, Default)]
pub struct GpuSnapshot {
    pub stats: GpuStats,
    pub processes: Vec<GpuProcess>,
    pub updated: String,
}

fn num(value: &str) -> f64 {
    let value = value.trim();
    if value.is_empty() || value.starts_with('[') {
        0.0
    } else {
        value.parse::<f64>().unwrap_or(0.0)
    }
}

fn nvidia_stats() -> GpuStats {
    let output = Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw,power.limit,fan.speed,clocks.gr,clocks.mem",
            "--format=csv,noheader,nounits",
        ])
        .output();

    let Ok(output) = output else {
        return GpuStats::default();
    };
    if !output.status.success() {
        return GpuStats::default();
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let Some(line) = text.lines().next() else {
        return GpuStats::default();
    };
    let values: Vec<&str> = line.split(',').map(|v| v.trim()).collect();
    if values.len() < 10 {
        return GpuStats::default();
    }

    GpuStats {
        name: values[0].to_string(),
        used_mb: num(values[1]),
        total_mb: num(values[2]),
        load: num(values[3]),
        temp: num(values[4]),
        power: num(values[5]),
        power_limit: num(values[6]),
        fan: num(values[7]),
        clock: num(values[8]),
        mem_clock: num(values[9]),
        available: true,
    }
}

fn powershell(script: &str) -> Vec<(u32, f64)> {
    let Ok(output) = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", script])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut result = Vec::new();
    for line in text.lines() {
        if let Some((pid, value)) = line.split_once('|') {
            if let (Ok(pid), Ok(value)) = (pid.trim().parse::<u32>(), value.trim().parse::<f64>()) {
                result.push((pid, value));
            }
        }
    }
    result
}

fn aggregate(pairs: Vec<(u32, f64)>) -> HashMap<u32, f64> {
    let mut map: HashMap<u32, f64> = HashMap::new();
    for (pid, value) in pairs {
        *map.entry(pid).or_insert(0.0) += value;
    }
    map
}

const VRAM_SCRIPT: &str = r#"
Get-Counter '\GPU Process Memory(*)\Dedicated Usage' |
Select-Object -ExpandProperty CounterSamples |
Where-Object {$_.CookedValue -gt 0} |
ForEach-Object {
    if ($_.InstanceName -match 'pid_(\d+)_') {
        "$($Matches[1])|$([math]::Round($_.CookedValue / 1MB, 0))"
    }
}
"#;

const GPU_SCRIPT: &str = r#"
Get-Counter '\GPU Engine(*)\Utilization Percentage' |
Select-Object -ExpandProperty CounterSamples |
Where-Object {$_.CookedValue -gt 0} |
ForEach-Object {
    if ($_.InstanceName -match 'pid_(\d+)_') {
        "$($Matches[1])|$($_.CookedValue)"
    }
}
"#;

fn process_names(pids: &[u32]) -> HashMap<u32, String> {
    if pids.is_empty() {
        return HashMap::new();
    }
    let ids: Vec<String> = pids.iter().map(|p| p.to_string()).collect();
    let script = format!(
        "Get-Process -Id {} -ErrorAction SilentlyContinue | Select-Object Id,ProcessName | ForEach-Object {{ \"$($_.Id)|$($_.ProcessName)\" }}",
        ids.join(",")
    );

    let Ok(output) = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .output()
    else {
        return HashMap::new();
    };

    let text = String::from_utf8_lossy(&output.stdout);
    let mut names = HashMap::new();
    for line in text.lines() {
        if let Some((pid, name)) = line.split_once('|') {
            if let Ok(pid) = pid.trim().parse::<u32>() {
                names.insert(pid, name.trim().to_string());
            }
        }
    }
    names
}

fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        % 86_400;
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

/// Collect one complete GPU snapshot.
pub fn collect() -> GpuSnapshot {
    let stats = nvidia_stats();
    let vram = aggregate(powershell(VRAM_SCRIPT));
    let gpu = aggregate(powershell(GPU_SCRIPT));

    let mut pids: Vec<u32> = vram.keys().chain(gpu.keys()).copied().collect();
    pids.sort_unstable();
    pids.dedup();

    let names = process_names(&pids);
    let processes: Vec<GpuProcess> = pids
        .into_iter()
        .map(|pid| GpuProcess {
            pid,
            name: names.get(&pid).cloned().unwrap_or_else(|| format!("PID {}", pid)),
            vram_mb: vram.get(&pid).copied().unwrap_or(0.0),
            gpu: gpu.get(&pid).copied().unwrap_or(0.0).min(100.0),
        })
        .collect();

    GpuSnapshot {
        stats,
        processes,
        updated: timestamp(),
    }
}

/// Ask Windows to terminate a process tree (`taskkill /PID n /T /F`).
pub fn end_process(pid: u32) -> std::io::Result<std::process::ExitStatus> {
    Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).status()
}
