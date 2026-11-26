//! Mem Reduct - lightweight real-time memory & GPU management (Rust port).
//!
//! Original C implementation: https://github.com/henrypp/memreduct
//! GPU dashboard inspired by script.py.

mod app;
mod clean;
mod config;
mod cpu;
mod ffi;
mod gpu;
mod memory;
mod rammap;
mod tray;
mod util;

use std::thread;
use std::time::Duration;

use clean::{
    clean_memory, is_elevated, mask_names, require_admin, CleanResult, CleanSource,
    REDUCT_MASK_ALL, REDUCT_MASK_FREEZES,
};
use config::Config;
use util::{format_bytes, unix_seconds};

const VERSION: &str = "0.3.0";

fn print_status() {
    let info = memory::get_memory_info();
    println!("Physical memory");
    println!("  Total : {}", format_bytes(info.total_bytes));
    println!("  Used  : {} ({:.1}%)", format_bytes(info.used_bytes), info.percent);
    println!("  Free  : {}", format_bytes(info.free_bytes));
    println!("System cache");
    println!("  Current: {} ({:.1}% of peak {})", format_bytes(info.cache_current), info.cache_percent, format_bytes(info.cache_total));
    println!("Page file");
    println!("  Total : {}", format_bytes(info.total_pagefile));
    println!("  Free  : {}", format_bytes(info.avail_pagefile));

    let gpu = gpu::collect();
    println!("GPU");
    if gpu.stats.available {
        println!("  {} ", gpu.stats.name);
        println!("  VRAM : {:.0} / {:.0} MB", gpu.stats.used_mb, gpu.stats.total_mb);
        println!("  Load : {:.0}%  Temp: {:.0}°C  Power: {:.0}/{:.0} W", gpu.stats.load, gpu.stats.temp, gpu.stats.power, gpu.stats.power_limit);
    } else {
        println!("  No NVIDIA GPU detected");
    }
}

fn print_result(result: &CleanResult, verbose: bool) {
    println!("{} [{}]", result.summary(), result.source.label());
    println!("  Regions: {}", mask_names(result.mask).join(", "));
    if verbose {
        println!(
            "  Used memory: {} -> {} ({:.1}% after)",
            format_bytes(result.before),
            format_bytes(result.after),
            result.memory.percent
        );
        for step in &result.steps {
            println!(
                "  {:44} {} (NTSTATUS 0x{:08X})",
                step.name,
                if step.ok() { "OK" } else { "FAILED" },
                step.status as u32
            );
        }
    }
}

fn parse_mask(arg: &str) -> Option<u32> {
    let trimmed = arg.trim_start_matches("0x").trim_start_matches("0X");
    u32::from_str_radix(trimmed, 16).ok()
}

fn run_clean(mask: u32, verbose: bool) -> i32 {
    if !is_elevated() {
        eprintln!("Warning: not running as administrator - cleaning may fail without privileges.");
    }
    let result = clean_memory(mask, CleanSource::Cmdline, &[]);
    print_result(&result, verbose);
    0
}

fn run_monitor(config: &mut Config, threshold: u32, interval_minutes: u32) -> i32 {
    if !is_elevated() {
        eprintln!("Warning: not running as administrator - automatic cleaning may fail.");
    }

    println!(
        "Monitoring memory. Auto-clean at {}% (min interval {} min). Press Ctrl+C to stop.",
        threshold, interval_minutes
    );

    loop {
        let info = memory::get_memory_info();
        print!(
            "\rMemory: {} / {} ({:.1}%)   ",
            format_bytes(info.used_bytes),
            format_bytes(info.total_bytes),
            info.percent
        );

        let now = unix_seconds();
        let last = config.last_reduct();
        let elapsed = if last == 0 { u64::MAX } else { now.saturating_sub(last) };
        let cooldown = 30u64;

        let threshold_due = info.percent >= threshold as f64 && elapsed >= cooldown;
        let interval_due = config.interval_enable() && elapsed >= interval_minutes as u64 * 60;

        if threshold_due || interval_due {
            println!();
            let mask = config.effective_auto_mask();
            let result = clean_memory(mask, CleanSource::Auto, &[]);
            print_result(&result, false);
            config.set_u64("StatisticLastReduct", unix_seconds());
            let _ = config.save();
        }

        thread::sleep(Duration::from_millis(1000));
    }
}

fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        format!("{:<width$}", text, width = width)
    } else {
        text.chars().take(width.saturating_sub(1)).collect::<String>() + "…"
    }
}

fn print_processes(top: usize) -> i32 {
    let mut collector = cpu::CpuCollector::new();
    collector.collect(); // prime the counters
    thread::sleep(Duration::from_millis(1000));
    let snapshot = collector.collect();

    println!(
        "CPU: {:.1}% across {} logical processors",
        snapshot.total, snapshot.core_count
    );
    println!(
        "Per core: {}",
        snapshot
            .core_loads
            .iter()
            .map(|load| format!("{:.0}%", load))
            .collect::<Vec<_>>()
            .join(" ")
    );
    println!(
        "{:<8} {:<26} {:>7} {:>12} {:>12} {:>7} {:>8} {}",
        "PID", "PROCESS", "CPU%", "WORKING SET", "PRIVATE", "THREADS", "HANDLES", "PRIORITY"
    );
    let mut rows = snapshot.processes;
    rows.sort_by(|a, b| b.cpu.partial_cmp(&a.cpu).unwrap_or(std::cmp::Ordering::Equal));
    for process in rows.iter().take(top) {
        println!(
            "{:<8} {} {:>7.2} {:>12} {:>12} {:>7} {:>8} {}",
            process.pid,
            fit(&process.name, 26),
            process.cpu,
            format_bytes((process.working_set_mb * 1024.0 * 1024.0) as u64),
            format_bytes((process.private_mb * 1024.0 * 1024.0) as u64),
            process.threads,
            process.handles,
            cpu::priority_name(process.priority)
        );
    }
    0
}

fn print_rammap() -> i32 {
    let snapshot = rammap::collect();
    if !snapshot.available {
        eprintln!("Unable to query the system memory lists (administrator rights may be required).");
        return 1;
    }

    println!(
        "RAMMap memory lists (page size {} bytes, updated {})",
        snapshot.page_size, snapshot.updated
    );
    let rows = [
        ("Zeroed", snapshot.zeroed),
        ("Free", snapshot.free),
        ("Standby (all priorities)", snapshot.standby()),
        ("Modified", snapshot.modified),
        ("Modified no-write", snapshot.modified_no_write),
        ("Modified pagefile", snapshot.modified_pagefile),
        ("Repurposed since boot", snapshot.repurposed()),
        ("Bad pages", snapshot.bad),
    ];
    for (label, pages) in rows {
        println!("  {:<26} {:>10} pages  {:>12}", label, pages, format_bytes(pages * snapshot.page_size));
    }
    let priorities: Vec<String> = snapshot
        .standby_priority
        .iter()
        .enumerate()
        .map(|(i, pages)| format!("P{}: {}", i, format_bytes(pages * snapshot.page_size)))
        .collect();
    println!("  Standby by priority: {}", priorities.join(", "));
    0
}

fn run_purge(target: &str, verbose: bool) -> i32 {
    let Some(mask) = rammap::mask_for(target) else {
        eprintln!(
            "Unknown purge target '{}'. Use: working, modified, standby, low, cache, volume, all.",
            target
        );
        return 1;
    };
    if !is_elevated() {
        eprintln!("Warning: not running as administrator - purging may fail without privileges.");
    }
    let result = rammap::purge(mask);
    print_result(&result, verbose);
    0
}

fn print_help() {
    println!("Mem Reduct {} - Rust port", VERSION);
    println!();
    println!("Usage: memreduct [command] [options]");
    println!();
    println!("Commands:");
    println!("  (none)                  Start the GUI (requires administrator)");
    println!("  status                  Show current memory and GPU usage");
    println!("  clean                   Clean the default memory regions");
    println!("  clean --full            Clean all memory regions");
    println!("  monitor                 Continuously monitor and auto-clean");
    println!("  processes               Show top processes by CPU usage");
    println!("  rammap                  Show the memory-list breakdown (RAMMap style)");
    println!("  purge <target>          Purge one memory list (see targets below)");
    println!("  help                    Show this help");
    println!();
    println!("Options:");
    println!("  --mask <hex>            Cleaning mask (e.g. --mask FF)");
    println!("  --allow-freezes         Include standby/modified lists");
    println!("  --threshold <pct>       Auto-clean threshold for monitor");
    println!("  --interval <min>        Minimum minutes between auto-cleans");
    println!("  --top <n>               Number of processes to print (default 20)");
    println!("  -v, --verbose           Show detailed NTSTATUS of every operation");
    println!();
    println!("Purge targets: working, modified, standby, low, cache, volume, all");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut config = Config::load();

    if args.is_empty() {
        if !require_admin() {
            std::process::exit(1);
        }
        app::run();
        return;
    }

    let command = args[0].as_str();
    let verbose = args.iter().any(|a| a == "-v" || a == "--verbose");

    match command {
        "help" | "-help" | "--help" | "/?" | "-h" => print_help(),

        "status" | "-status" => print_status(),

        "clean" | "-clean" | "/clean" => {
            let full = args.iter().any(|a| a == "--full" || a.eq_ignore_ascii_case("-clean:full"));
            let mut mask = if full {
                REDUCT_MASK_ALL
            } else {
                config.reduct_mask()
            };
            if let Some(pos) = args.iter().position(|a| a == "--mask") {
                if let Some(value) = args.get(pos + 1).and_then(|s| parse_mask(s)) {
                    mask = value;
                }
            }
            if args.iter().any(|a| a == "--allow-freezes") {
                mask |= REDUCT_MASK_FREEZES;
            }
            std::process::exit(run_clean(mask, verbose));
        }

        "monitor" | "-monitor" => {
            let threshold = args
                .iter()
                .position(|a| a == "--threshold")
                .and_then(|p| args.get(p + 1))
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or_else(|| config.auto_value());
            let interval = args
                .iter()
                .position(|a| a == "--interval")
                .and_then(|p| args.get(p + 1))
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or_else(|| config.auto_interval());
            std::process::exit(run_monitor(&mut config, threshold, interval));
        }

        "processes" | "-processes" | "ps" => {
            let top = args
                .iter()
                .position(|a| a == "--top")
                .and_then(|p| args.get(p + 1))
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(20);
            std::process::exit(print_processes(top));
        }

        "rammap" | "-rammap" => {
            std::process::exit(print_rammap());
        }

        "purge" | "-purge" => {
            let target = args.get(1).map(String::as_str).unwrap_or("all");
            std::process::exit(run_purge(target, verbose));
        }

        "tray" | "-tray" => {
            if !require_admin() {
                std::process::exit(1);
            }
            app::run();
        }

        other => {
            eprintln!("Unknown command: {}", other);
            print_help();
            std::process::exit(1);
        }
    }
}
