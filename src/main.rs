//! Mem Reduct - lightweight real-time memory & GPU management (Rust port).
//!
//! Original C implementation: https://github.com/henrypp/memreduct
//! GPU dashboard inspired by script.py.

mod app;
mod clean;
mod config;
mod ffi;
mod gpu;
mod memory;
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

const VERSION: &str = "0.2.0";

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
    let result = clean_memory(mask, CleanSource::Cmdline);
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
            let result = clean_memory(mask, CleanSource::Auto);
            print_result(&result, false);
            config.set_u64("StatisticLastReduct", unix_seconds());
            let _ = config.save();
        }

        thread::sleep(Duration::from_millis(1000));
    }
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
    println!("  help                    Show this help");
    println!();
    println!("Options:");
    println!("  --mask <hex>            Cleaning mask (e.g. --mask FF)");
    println!("  --allow-freezes         Include standby/modified lists");
    println!("  --threshold <pct>       Auto-clean threshold for monitor");
    println!("  --interval <min>        Minimum minutes between auto-cleans");
    println!("  -v, --verbose           Show detailed NTSTATUS of every operation");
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
