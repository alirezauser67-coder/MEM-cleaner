//! The main egui application: modern dark dashboard with asynchronous work.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use egui::{
    Color32, Context, Frame, Grid, Layout, ProgressBar, RichText, ScrollArea, Sense, Stroke,
    TextEdit, Ui, Vec2, ViewportBuilder, Window,
};

use crate::clean::{
    clean_memory, CleanResult, CleanSource, REDUCT_COMBINEMEMORYLISTS, REDUCT_MASK_ALL,
    REDUCT_MODIFIEDFILECACHE, REDUCT_MODIFIEDLIST, REDUCT_REGISTRYCACHE, REDUCT_STANDBYLIST,
    REDUCT_STANDBYPRIORITY0LIST, REDUCT_SYSTEMFILECACHE, REDUCT_WORKINGSET,
};
use crate::config::Config;
use crate::cpu::{self, CpuCollector, CpuSnapshot, PRIORITY_CLASSES};
use crate::gpu::{end_process, collect, GpuSnapshot};
use crate::memory::{get_memory_info, MemoryInfo};
use crate::rammap::{self, RamSnapshot, PURGE_ACTIONS};
use crate::tray::{spawn as spawn_tray, TrayCmd, TrayUpdate};
use crate::util::{format_bytes, to_wide, unix_seconds, uptime_string};

const HISTORY: usize = 60;

// Palette (from script.py)
const BG: (u8, u8, u8) = (8, 11, 16);
const CARD: (u8, u8, u8) = (17, 24, 32);
const CARD2: (u8, u8, u8) = (21, 29, 39);
const BORDER: (u8, u8, u8) = (32, 43, 56);
const TEXT: (u8, u8, u8) = (237, 242, 247);
const MUTED: (u8, u8, u8) = (127, 141, 160);
const CYAN: (u8, u8, u8) = (94, 234, 212);
const BLUE: (u8, u8, u8) = (96, 165, 250);
const PURPLE: (u8, u8, u8) = (167, 139, 250);
const ORANGE: (u8, u8, u8) = (251, 191, 36);
const RED: (u8, u8, u8) = (251, 113, 133);
const GREEN: (u8, u8, u8) = (74, 222, 128);

fn col(c: (u8, u8, u8)) -> Color32 {
    Color32::from_rgb(c.0, c.1, c.2)
}

#[derive(Debug)]
pub struct CleanReq {
    pub mask: u32,
    pub source: CleanSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortCol {
    Pid,
    Name,
    Vram,
    Gpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcSort {
    Pid,
    Parent,
    Name,
    Cpu,
    WorkingSet,
    Private,
    Threads,
    Handles,
    Priority,
}

struct ActionResult {
    ok: bool,
    message: String,
}

#[derive(Clone, Copy)]
enum ProcessAction {
    Terminate,
    Suspend,
    Resume,
    Priority(u32),
    Affinity(usize),
    Efficiency(cpu::EfficiencyConfig),
    Trim,
}

// ---------------------------------------------------------------------------
// Worker threads
// ---------------------------------------------------------------------------

fn spawn_workers(
    config: Arc<Mutex<Config>>,
    details_tx: Sender<(u32, String)>,
) -> (
    Receiver<GpuSnapshot>,
    Receiver<CpuSnapshot>,
    Receiver<RamSnapshot>,
    Receiver<CleanResult>,
    Sender<CleanReq>,
    Arc<AtomicBool>,
) {
    let stop = Arc::new(AtomicBool::new(false));

    // GPU statistics collector
    let (gpu_tx, gpu_rx) = channel();
    let gpu_stop = stop.clone();
    thread::spawn(move || {
        while !gpu_stop.load(Ordering::Relaxed) {
            let snapshot = collect();
            if gpu_tx.send(snapshot).is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(1200));
        }
    });

    // CPU / process sampler. The collector is stateful: the first sample only
    // primes per-process times and subsequent samples produce CPU deltas.
    let (cpu_tx, cpu_rx) = channel();
    let cpu_stop = stop.clone();
    thread::spawn(move || {
        let mut collector = CpuCollector::new();
        let _ = collector.collect();
        while !cpu_stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(1000));
            let snapshot = collector.collect();
            if cpu_tx.send(snapshot).is_err() {
                break;
            }
        }
    });

    // RAMMap-style memory list sampler (NtQuerySystemInformation only).
    let (ram_tx, ram_rx) = channel();
    let ram_stop = stop.clone();
    thread::spawn(move || {
        while !ram_stop.load(Ordering::Relaxed) {
            let snapshot = rammap::collect();
            if ram_tx.send(snapshot).is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(1500));
        }
    });

    // Cleanup worker - the UI thread never runs NtSetSystemInformation.
    let (clean_tx, clean_rx): (Sender<CleanReq>, Receiver<CleanReq>) = channel();
    let (result_tx, result_rx) = channel();
    let clean_stop = stop.clone();
    let clean_config = config.clone();
    thread::spawn(move || {
        while !clean_stop.load(Ordering::Relaxed) {
            match clean_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(req) => {
                    let excludes = clean_config.lock().unwrap().clean_excludes();
                    let result = clean_memory(req.mask, req.source, &excludes);
                    if result_tx.send(result).is_err() {
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    // Automatic cleanup scheduler
    let auto_stop = stop.clone();
    let auto_config = config.clone();
    let auto_tx = clean_tx.clone();
    thread::spawn(move || {
        while !auto_stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(1000));
            let (enabled, interval_enabled, threshold, last, percent) = {
                let cfg = auto_config.lock().unwrap();
                (
                    cfg.auto_enable(),
                    cfg.interval_enable(),
                    cfg.auto_value(),
                    cfg.last_reduct(),
                    get_memory_info().percent,
                )
            };

            let now = unix_seconds();
            let elapsed = if last == 0 { u64::MAX } else { now.saturating_sub(last) };
            let due = (enabled && percent >= threshold as f64 && elapsed >= 30)
                || (interval_enabled
                    && elapsed >= auto_config.lock().unwrap().auto_interval() as u64 * 60);

            // WinMemClean-style policy: purge cold standby pages when the
            // priority-0 list alone exceeds the configured size.
            let (standby_enabled, standby_threshold) = {
                let cfg = auto_config.lock().unwrap();
                (cfg.auto_standby_enable(), cfg.auto_standby_threshold_mb())
            };
            let standby_due = if standby_enabled && elapsed >= 30 {
                let lists = rammap::collect();
                lists.available && lists.bytes(lists.standby_priority[0]) >= standby_threshold as f64
            } else {
                false
            };

            if due || standby_due {
                let mask = if standby_due && !due {
                    REDUCT_STANDBYPRIORITY0LIST
                } else {
                    auto_config.lock().unwrap().effective_auto_mask()
                };
                if auto_tx
                    .send(CleanReq {
                        mask,
                        source: CleanSource::Auto,
                    })
                    .is_err()
                {
                    break;
                }
                let mut cfg = auto_config.lock().unwrap();
                cfg.set_u64("StatisticLastReduct", now);
                let _ = cfg.save();
            }
        }
    });

    // Process details are fetched on demand, never on the UI thread.
    let _ = details_tx; // kept alive by the caller
    (gpu_rx, cpu_rx, ram_rx, result_rx, clean_tx, stop)
}

// ---------------------------------------------------------------------------
// Application
// ---------------------------------------------------------------------------

pub struct MemReductApp {
    config: Arc<Mutex<Config>>,
    stop: Arc<AtomicBool>,
    clean_tx: Sender<CleanReq>,
    details_tx: Sender<(u32, String)>,
    tray_updates: Sender<TrayUpdate>,
    tray_cmds: Receiver<TrayCmd>,
    gpu_rx: Receiver<GpuSnapshot>,
    cpu_rx: Receiver<CpuSnapshot>,
    ram_rx: Receiver<RamSnapshot>,
    result_rx: Receiver<CleanResult>,
    details_rx: Receiver<(u32, String)>,
    action_tx: Sender<ActionResult>,
    action_rx: Receiver<ActionResult>,

    memory: MemoryInfo,
    gpu: GpuSnapshot,
    cpu: CpuSnapshot,
    ram: RamSnapshot,
    mem_history: VecDeque<f64>,
    gpu_history: VecDeque<f64>,
    vram_history: VecDeque<f64>,
    cpu_history: VecDeque<f64>,
    last_result: Option<CleanResult>,
    toast: Option<(String, Instant)>,

    proc_search: String,
    proc_sort: ProcSort,
    proc_sort_desc: bool,
    cpu_selected_pid: Option<u32>,
    cpu_confirm_end: Option<u32>,
    process_full_view: bool,
    efficiency_target: Option<u32>,
    efficiency_before: Option<cpu::EfficiencyState>,
    efficiency_set_power: bool,
    efficiency_power_on: bool,
    efficiency_set_io: bool,
    efficiency_io_low: bool,

    search: String,
    sort_col: SortCol,
    sort_desc: bool,
    selected_pid: Option<u32>,
    detail_pid: Option<u32>,
    detail_text: String,
    confirm_end: Option<u32>,
    paused: bool,
    cleaning: bool,

    auto_enable: bool,
    threshold: u32,
    interval_enable: bool,
    interval: u32,
    allow_freezes: bool,
    auto_standby: bool,
    standby_threshold: u32,
    exclude_names: Vec<String>,
    balloon: bool,
    sound: bool,
    warning: u32,
    danger: u32,

    next_update: Instant,
}

impl MemReductApp {
    fn new(config: Arc<Mutex<Config>>) -> Self {
        let (details_tx, details_rx) = channel();
        let (gpu_rx, cpu_rx, ram_rx, result_rx, clean_tx, stop) =
            spawn_workers(config.clone(), details_tx.clone());
        let (action_tx, action_rx) = channel();

        let (tray_updates, tray_update_rx) = channel();
        let (tray_cmd_tx, tray_cmds) = channel();
        spawn_tray(tray_update_rx, tray_cmd_tx);

        let settings = {
            let cfg = config.lock().unwrap();
            (
                cfg.auto_enable(),
                cfg.auto_value(),
                cfg.interval_enable(),
                cfg.auto_interval(),
                cfg.get_bool("IsAllowStandbyListCleanup", false),
                cfg.auto_standby_enable(),
                cfg.auto_standby_threshold_mb(),
                cfg.clean_excludes(),
                cfg.get_bool("BalloonCleanResults", true),
                cfg.get_bool("IsNotificationsSound", true),
                cfg.warning_level(),
                cfg.danger_level(),
            )
        };
        Self {
            config,
            stop,
            clean_tx,
            details_tx: details_tx.clone(),
            tray_updates,
            tray_cmds,
            gpu_rx,
            cpu_rx,
            ram_rx,
            result_rx,
            details_rx,
            action_tx,
            action_rx,
            memory: get_memory_info(),
            gpu: GpuSnapshot::default(),
            cpu: CpuSnapshot::default(),
            ram: RamSnapshot::default(),
            mem_history: VecDeque::new(),
            gpu_history: VecDeque::new(),
            vram_history: VecDeque::new(),
            cpu_history: VecDeque::new(),
            last_result: None,
            toast: None,
            proc_search: String::new(),
            proc_sort: ProcSort::Cpu,
            proc_sort_desc: true,
            cpu_selected_pid: None,
            cpu_confirm_end: None,
            process_full_view: false,
            efficiency_target: None,
            efficiency_before: None,
            efficiency_set_power: true,
            efficiency_power_on: true,
            efficiency_set_io: true,
            efficiency_io_low: true,
            search: String::new(),
            sort_col: SortCol::Vram,
            sort_desc: true,
            selected_pid: None,
            detail_pid: None,
            detail_text: String::new(),
            confirm_end: None,
            paused: false,
            cleaning: false,
            auto_enable: settings.0,
            threshold: settings.1,
            interval_enable: settings.2,
            interval: settings.3,
            allow_freezes: settings.4,
            auto_standby: settings.5,
            standby_threshold: settings.6,
            exclude_names: settings.7,
            balloon: settings.8,
            sound: settings.9,
            warning: settings.10,
            danger: settings.11,
            next_update: Instant::now(),
        }
    }

    fn save_settings(&self) {
        let mut cfg = self.config.lock().unwrap();
        cfg.set_bool("AutoreductEnable", self.auto_enable);
        cfg.set_u32("AutoreductValue", self.threshold);
        cfg.set_bool("AutoreductIntervalEnable", self.interval_enable);
        cfg.set_u32("AutoreductIntervalValue", self.interval);
        cfg.set_bool("IsAllowStandbyListCleanup", self.allow_freezes);
        cfg.set_bool("AutoStandbyEnable", self.auto_standby);
        cfg.set_u32("AutoStandbyThresholdMB", self.standby_threshold);
        cfg.set_clean_excludes(&self.exclude_names);
        cfg.set_bool("BalloonCleanResults", self.balloon);
        cfg.set_bool("IsNotificationsSound", self.sound);
        cfg.set_u32("TrayLevelWarning", self.warning);
        cfg.set_u32("TrayLevelDanger", self.danger);
        let _ = cfg.save();
    }

    fn request_clean_mask(&mut self, mask: u32) {
        if self
            .clean_tx
            .send(CleanReq {
                mask,
                source: CleanSource::Manual,
            })
            .is_ok()
        {
            self.cleaning = true;
            self.toast = Some(("Cleaning started...".to_string(), Instant::now()));
        }
    }

    fn request_clean(&mut self, all: bool) {
        let mask = if all {
            REDUCT_MASK_ALL
        } else {
            self.config.lock().unwrap().reduct_mask()
        };
        self.request_clean_mask(mask);
    }

    /// Fetch process details in the background (shared by both process tables).
    fn request_details(&mut self, pid: u32) {
        self.detail_pid = Some(pid);
        self.detail_text = "Loading...".to_string();
        let tx = self.details_tx.clone();
        thread::spawn(move || {
            let script = format!(
                "Get-Process -Id {} -ErrorAction SilentlyContinue | Format-List *",
                pid
            );
            let text = std::process::Command::new("powershell")
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
                .unwrap_or_else(|_| "Unable to query process".to_string());
            let _ = tx.send((pid, text));
        });
    }

    /// Run a process control action off the UI thread and report the outcome.
    fn spawn_action(&self, pid: u32, action: ProcessAction) {
        let tx = self.action_tx.clone();
        thread::spawn(move || {
            let outcome = match action {
                ProcessAction::Terminate => {
                    cpu::terminate(pid).map(|_| format!("Terminated PID {}", pid))
                }
                ProcessAction::Suspend => {
                    cpu::suspend(pid).map(|_| format!("Suspended PID {}", pid))
                }
                ProcessAction::Resume => cpu::resume(pid).map(|_| format!("Resumed PID {}", pid)),
                ProcessAction::Priority(class) => cpu::set_priority(pid, class)
                    .map(|_| format!("Priority of PID {} set to {}", pid, cpu::priority_name(class))),
                ProcessAction::Affinity(mask) => cpu::set_affinity(pid, mask)
                    .map(|_| format!("Affinity of PID {} updated", pid)),
                ProcessAction::Efficiency(config) => cpu::apply_efficiency(pid, config)
                    .map(|changes| format!("PID {}: {}", pid, changes)),
                ProcessAction::Trim => {
                    cpu::trim_working_set(pid).map(|_| format!("Trimmed working set of PID {}", pid))
                }
            };
            let _ = tx.send(ActionResult {
                ok: outcome.is_ok(),
                message: outcome.unwrap_or_else(|error| error),
            });
        });
    }

    /// Open the efficiency preview dialog for the selected process.
    fn open_efficiency(&mut self, restore: bool) {
        let Some(pid) = self.cpu_selected_pid else {
            self.toast = Some(("Select a process first".to_string(), Instant::now()));
            return;
        };
        self.efficiency_before = cpu::query_efficiency(pid);
        self.efficiency_target = Some(pid);
        self.efficiency_set_power = true;
        self.efficiency_set_io = true;
        self.efficiency_power_on = !restore;
        self.efficiency_io_low = !restore;
    }

    /// Add / remove the selected process from working-set trim exclusions.
    fn toggle_exclude(&mut self) {
        let Some(pid) = self.cpu_selected_pid else {
            self.toast = Some(("Select a process first".to_string(), Instant::now()));
            return;
        };
        let Some(name) = self
            .cpu
            .processes
            .iter()
            .find(|p| p.pid == pid)
            .map(|p| p.name.clone())
        else {
            return;
        };
        let message = if let Some(index) = self
            .exclude_names
            .iter()
            .position(|ex| ex.eq_ignore_ascii_case(&name))
        {
            self.exclude_names.remove(index);
            format!("{} included in future cleans", name)
        } else {
            self.exclude_names.push(name.clone());
            format!("{} excluded from working-set trims", name)
        };
        self.save_settings();
        self.toast = Some((message, Instant::now()));
    }

    /// Clean only the areas that are actually large right now. This avoids
    /// needless standby purges (and their freezes) when there is little cache.
    fn smart_clean(&mut self) {
        let ram = &self.ram;
        let mut mask = REDUCT_WORKINGSET
            | REDUCT_SYSTEMFILECACHE
            | REDUCT_MODIFIEDFILECACHE
            | REDUCT_REGISTRYCACHE
            | REDUCT_COMBINEMEMORYLISTS;
        if ram.bytes(ram.standby()) >= 512.0 {
            mask |= REDUCT_STANDBYLIST;
        }
        if ram.bytes(ram.standby_priority[0]) >= 64.0 {
            mask |= REDUCT_STANDBYPRIORITY0LIST;
        }
        if ram.bytes(ram.modified) >= 64.0 {
            mask |= REDUCT_MODIFIEDLIST;
        }
        self.request_clean_mask(mask);
    }

    fn poll_channels(&mut self) {
        while let Ok(snap) = self.gpu_rx.try_recv() {
            if !self.paused {
                self.gpu = snap;
                push(&mut self.gpu_history, self.gpu.stats.load, HISTORY);
                push(&mut self.vram_history, self.gpu.stats.used_mb, HISTORY);
            }
        }

        while let Ok(snap) = self.cpu_rx.try_recv() {
            if !self.paused {
                self.cpu = snap;
                push(&mut self.cpu_history, self.cpu.total, HISTORY);
            }
        }

        while let Ok(snap) = self.ram_rx.try_recv() {
            self.ram = snap;
        }

        while let Ok(result) = self.result_rx.try_recv() {
            self.cleaning = false;
            self.last_result = Some(result.clone());
            self.toast = Some((result.summary(), Instant::now()));
            let _ = self.tray_updates.send(TrayUpdate {
                percent: self.memory.percent,
                level: level(self.memory.percent, self.warning, self.danger),
                tip: tray_tip(&self.memory),
                message: if self.balloon { Some(result.summary()) } else { None },
            });
        }

        while let Ok(cmd) = self.tray_cmds.try_recv() {
            match cmd {
                TrayCmd::Clean => self.request_clean(false),
                TrayCmd::CleanAll => self.request_clean(true),
                TrayCmd::Exit => {
                    self.stop.store(true, Ordering::Relaxed);
                    // Handled by the update loop below.
                }
            }
        }

        while let Ok((pid, text)) = self.details_rx.try_recv() {
            if self.detail_pid == Some(pid) {
                self.detail_text = text;
            }
        }

        while let Ok(result) = self.action_rx.try_recv() {
            let message = if result.ok {
                result.message
            } else {
                format!("Error: {}", result.message)
            };
            self.toast = Some((message, Instant::now()));
        }

        if Instant::now() >= self.next_update {
            self.next_update = Instant::now() + Duration::from_millis(700);
            self.memory = get_memory_info();
            push(&mut self.mem_history, self.memory.percent, HISTORY);
            let _ = self.tray_updates.send(TrayUpdate {
                percent: self.memory.percent,
                level: level(self.memory.percent, self.warning, self.danger),
                tip: tray_tip(&self.memory),
                message: None,
            });
        }
    }

    fn set_theme(ctx: &Context) {
        let mut visuals = egui::Visuals::dark();
        visuals.window_fill = col(CARD);
        visuals.panel_fill = col(BG);
        visuals.extreme_bg_color = col(CARD2);
        visuals.faint_bg_color = col(CARD2);
        visuals.widgets.noninteractive.bg_fill = col(CARD);
        visuals.widgets.noninteractive.fg_stroke.color = col(TEXT);
        visuals.widgets.inactive.bg_fill = col(CARD2);
        visuals.widgets.inactive.fg_stroke.color = col(TEXT);
        visuals.widgets.hovered.bg_fill = col(BORDER);
        visuals.widgets.active.bg_fill = col(BORDER);
        visuals.selection.bg_fill = col((36, 59, 83));
        ctx.set_visuals(visuals);
    }
}

fn push(history: &mut VecDeque<f64>, value: f64, max: usize) {
    history.push_back(value);
    while history.len() > max {
        history.pop_front();
    }
}

fn level(percent: f64, warning: u32, danger: u32) -> usize {
    if percent >= danger as f64 {
        2
    } else if percent >= warning as f64 {
        1
    } else {
        0
    }
}

fn tray_tip(mem: &MemoryInfo) -> String {
    format!(
        "Mem Reduct\n{} / {} ({:.0}%)",
        format_bytes(mem.used_bytes),
        format_bytes(mem.total_bytes),
        mem.percent
    )
}

fn card(
    ui: &mut Ui,
    title: &str,
    value: &str,
    accent: (u8, u8, u8),
    width: f32,
    height: f32,
    tip: &'static str,
) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, height),
        Layout::top_down(egui::Align::LEFT),
        |ui| {
            Frame::NONE
                .fill(col(CARD))
                .stroke(Stroke::new(1.0, col(BORDER)))
                .corner_radius(8.0)
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.label(RichText::new(title).color(col(MUTED)).size(11.0).strong());
                    ui.add_space(4.0);
                    ui.label(RichText::new(value).color(col(accent)).size(19.0).strong())
                        .on_hover_text(tip);
                });
        },
    );
}

fn power_status() -> Option<crate::ffi::SYSTEM_POWER_STATUS> {
    let mut status = crate::ffi::SYSTEM_POWER_STATUS::default();
    if unsafe { crate::ffi::GetSystemPowerStatus(&mut status) } == 0
        || status.BatteryLifePercent == 255
    {
        None
    } else {
        Some(status)
    }
}

fn sparkline(ui: &mut Ui, values: &VecDeque<f64>, accent: (u8, u8, u8), height: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    if values.len() < 2 {
        return;
    }
    let max = values.iter().copied().fold(0.0_f64, f64::max).max(1.0);
    let points: Vec<egui::Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = rect.left() + (i as f32 / (values.len() - 1) as f32) * rect.width();
            let y = rect.bottom() - (*v / max) as f32 * rect.height();
            egui::pos2(x, y)
        })
        .collect();
    ui.painter().add(egui::Shape::line(points, Stroke::new(2.0, col(accent))));
}

fn colored_button(text: &str, accent: (u8, u8, u8)) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_string()).color(col(accent)).strong())
}

fn header(app: &mut MemReductApp, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("MEM REDUCT").size(25.0).strong().color(col(TEXT)));
        let gpu_name = if app.gpu.stats.available {
            app.gpu.stats.name.clone()
        } else {
            "No NVIDIA GPU detected".to_string()
        };
        ui.add_space(12.0);
        ui.label(RichText::new(gpu_name).size(11.0).color(col(MUTED)));
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(colored_button("Clean cache + memory", GREEN)).clicked() {
                app.request_clean_mask(REDUCT_MASK_ALL);
            }
            ui.add_space(10.0);
            let (text, color) = if app.paused {
                ("● PAUSED", col(ORANGE))
            } else {
                ("● LIVE", col(GREEN))
            };
            ui.label(RichText::new(text).size(11.0).strong().color(color));
        });
    });
    ui.add_space(8.0);
}

fn cards(app: &MemReductApp, ui: &mut Ui) {
    let mem = &app.memory;
    let stats = &app.gpu.stats;
    let battery = power_status();
    // Hide cards whose hardware is absent instead of showing a row of dashes.
    let mut count = 4usize;
    if stats.available {
        count += 4;
    }
    if battery.is_some() {
        count += 1;
    }
    let width = ((ui.available_width() - (count - 1) as f32 * 10.0) / count as f32).max(150.0);

    ui.horizontal_wrapped(|ui| {
        card(
            ui,
            "PHYSICAL MEMORY",
            &format!("{} ({:.0}%)", format_bytes(mem.used_bytes), mem.percent),
            CYAN,
            width,
            82.0,
            "RAM in use by processes and Windows",
        );
        card(
            ui,
            "SYSTEM CACHE",
            &format!("{} ({:.0}%)", format_bytes(mem.cache_current), mem.cache_percent),
            BLUE,
            width,
            82.0,
            "File cache kept in RAM to speed up disk access",
        );
        card(
            ui,
            "CPU LOAD",
            &format!("{:.0}%", app.cpu.total),
            GREEN,
            width,
            82.0,
            "Total processor usage across all logical cores",
        );
        card(
            ui,
            "STANDBY LIST",
            &format_bytes(app.ram.standby() * app.ram.page_size),
            PURPLE,
            width,
            82.0,
            "Cached file pages Windows can discard under memory pressure",
        );
        if stats.available {
            card(
                ui,
                "VRAM",
                &format!("{:.1} / {:.1} GB", stats.used_mb / 1024.0, stats.total_mb / 1024.0),
                PURPLE,
                width,
                82.0,
                "Dedicated video memory used / installed",
            );
            card(
                ui,
                "GPU LOAD",
                &format!("{:.0}%", stats.load),
                GREEN,
                width,
                82.0,
                "Current GPU utilisation",
            );
            card(
                ui,
                "TEMPERATURE",
                &format!("{:.0}°C", stats.temp),
                ORANGE,
                width,
                82.0,
                "GPU core temperature",
            );
            card(
                ui,
                "POWER",
                &format!("{:.0} / {:.0} W", stats.power, stats.power_limit),
                RED,
                width,
                82.0,
                "GPU power draw versus its configured limit",
            );
        }
        if let Some(status) = battery {
            let text = format!(
                "{}%{}",
                status.BatteryLifePercent,
                if status.ACLineStatus != 0 { " charging" } else { "" }
            );
            card(
                ui,
                "BATTERY",
                &text,
                ORANGE,
                width,
                82.0,
                "Battery charge level and charging state",
            );
        }
    });
    ui.add_space(6.0);
}

fn memory_panel(app: &mut MemReductApp, ui: &mut Ui) {
    Frame::NONE
        .fill(col(CARD))
        .stroke(Stroke::new(1.0, col(BORDER)))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.label(RichText::new("MEMORY CLEANER").size(15.0).strong().color(col(CYAN)));
            ui.separator();

            let mem = &app.memory;
            ui.label(
                RichText::new(format!("{} / {}", format_bytes(mem.used_bytes), format_bytes(mem.total_bytes)))
                    .size(22.0)
                    .strong()
                    .color(col(TEXT)),
            );
            let fill_color = if mem.percent >= app.danger as f64 {
                col(RED)
            } else if mem.percent >= app.warning as f64 {
                col(ORANGE)
            } else {
                col(GREEN)
            };
            ui.add(
                ProgressBar::new((mem.percent / 100.0) as f32)
                    .fill(fill_color)
                    .desired_width(ui.available_width())
                    .text(format!("{:.1}% used", mem.percent)),
            );
            ui.add_space(8.0);

            Grid::new("mem_stats").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                ui.label(RichText::new("Free").color(col(MUTED)));
                ui.label(format_bytes(mem.free_bytes));
                ui.label(RichText::new("System cache").color(col(MUTED)));
                ui.label(format_bytes(mem.cache_current));
                ui.label(RichText::new("Page file").color(col(MUTED)));
                ui.label(format!("{} free", format_bytes(mem.avail_pagefile)));
                ui.end_row();
            });

            ui.add_space(10.0);
            ui.label(RichText::new("HISTORY").size(10.0).strong().color(col(MUTED)));
            sparkline(ui, &app.mem_history, CYAN, 46.0);

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.add(colored_button("Clean memory", GREEN)).clicked() {
                    app.request_clean(false);
                }
                if ui.add(colored_button("Clean all regions", PURPLE)).clicked() {
                    app.request_clean(true);
                }
                if ui.add(colored_button("Smart clean", CYAN))
                    .on_hover_text("Clean only the areas that are actually large right now")
                    .clicked()
                {
                    app.smart_clean();
                }
                if ui.add(colored_button("Purge standby", BLUE)).clicked() {
                    app.request_clean_mask(REDUCT_STANDBYLIST);
                }
                if ui.add(colored_button("Purge low-prio", ORANGE)).clicked() {
                    app.request_clean_mask(REDUCT_STANDBYPRIORITY0LIST);
                }
                if app.cleaning {
                    ui.label(RichText::new("working...").color(col(ORANGE)));
                }
            });
            ui.add_space(6.0);
            let result_text = app.last_result.as_ref().map(|r| r.summary()).unwrap_or_else(|| "No cleanup yet".to_string());
            ui.label(RichText::new(result_text).color(col(MUTED)).size(11.0));
            if let Some(result) = &app.last_result {
                let failed = result.steps.iter().filter(|s| !s.ok()).count();
                if failed > 0 {
                    ui.label(
                        RichText::new(format!("{} operation(s) need elevation", failed))
                            .color(col(ORANGE))
                            .size(10.0),
                    );
                }
            }

            ui.add_space(12.0);
            ui.label(RichText::new("AUTOMATION").size(11.0).strong().color(col(MUTED)));
            ui.checkbox(&mut app.auto_enable, "Auto-clean at threshold");
            ui.add(egui::Slider::new(&mut app.threshold, 0..=100).text("Threshold %"));
            ui.checkbox(&mut app.interval_enable, "Auto-clean every interval");
            ui.add(egui::Slider::new(&mut app.interval, 1..=1440).text("Interval (min)"));
            ui.checkbox(&mut app.allow_freezes, "Allow standby / modified lists");
            ui.checkbox(
                &mut app.auto_standby,
                "Auto-purge cold standby when large",
            );
            ui.add(
                egui::Slider::new(&mut app.standby_threshold, 16..=4096)
                    .text("Cold standby MB"),
            );
            ui.checkbox(&mut app.balloon, "Balloon clean results");
            ui.checkbox(&mut app.sound, "Notification sound");
            ui.add(egui::Slider::new(&mut app.warning, 0..=100).text("Warning level"));
            ui.add(egui::Slider::new(&mut app.danger, 0..=100).text("Danger level"));
            if !app.exclude_names.is_empty() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new("EXCLUDED FROM WORKING-SET TRIM")
                        .size(10.0)
                        .strong()
                        .color(col(MUTED)),
                );
                ui.horizontal_wrapped(|ui| {
                    for name in app.exclude_names.clone() {
                        if ui.add(colored_button(&format!("{} x", name), MUTED)).clicked() {
                            app.exclude_names.retain(|n| !n.eq_ignore_ascii_case(&name));
                            app.save_settings();
                        }
                    }
                });
            }
            ui.horizontal(|ui| {
                if ui.add(colored_button("Apply settings", BLUE)).clicked() {
                    app.save_settings();
                    app.toast = Some(("Settings saved".to_string(), Instant::now()));
                }
                if ui.add(colored_button("Open config file", MUTED)).clicked() {
                    let path = app.config.lock().unwrap().path().clone();
                    let operation = to_wide("open");
                    let file = to_wide(&path.to_string_lossy());
                    unsafe {
                        crate::ffi::ShellExecuteW(
                            0,
                            operation.as_ptr(),
                            file.as_ptr(),
                            std::ptr::null(),
                            std::ptr::null(),
                            crate::ffi::SW_SHOWNORMAL,
                        );
                    }
                }
            });
        });
}

fn gpu_panel(app: &mut MemReductApp, ui: &mut Ui) {
    Frame::NONE
        .fill(col(CARD))
        .stroke(Stroke::new(1.0, col(BORDER)))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.label(RichText::new("GPU MONITOR").size(15.0).strong().color(col(BLUE)));
            ui.separator();

            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::singleline(&mut app.search)
                        .hint_text("Search process...")
                        .desired_width(180.0),
                );
                if ui.add(colored_button("Refresh", BLUE)).clicked() {
                    app.toast = Some(("Refreshing GPU data...".to_string(), Instant::now()));
                    // Collection happens on the worker thread every 1.2s.
                }
                let pause_text = if app.paused { "Resume" } else { "Pause" };
                if ui.add(colored_button(pause_text, ORANGE)).clicked() {
                    app.paused = !app.paused;
                }
            });
            ui.add_space(6.0);

            let stats = &app.gpu.stats;
            ui.horizontal(|ui| {
                ui.label(RichText::new("VRAM").size(10.0).color(col(MUTED)));
                ui.label(RichText::new(format!("{:.0} / {:.0} MB", stats.used_mb, stats.total_mb)).color(col(PURPLE)));
                ui.label(RichText::new("LOAD").size(10.0).color(col(MUTED)));
                ui.label(RichText::new(format!("{:.0}%", stats.load)).color(col(GREEN)));
                ui.label(RichText::new("TEMP").size(10.0).color(col(MUTED)));
                ui.label(RichText::new(format!("{:.0}°C", stats.temp)).color(col(ORANGE)));
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("FAN").size(10.0).color(col(MUTED)));
                ui.label(format!("{:.0}%", stats.fan));
                ui.label(RichText::new("CORE").size(10.0).color(col(MUTED)));
                ui.label(format!("{:.0} MHz", stats.clock));
                ui.label(RichText::new("MEM").size(10.0).color(col(MUTED)));
                ui.label(format!("{:.0} MHz", stats.mem_clock));
                ui.label(RichText::new("UPDATED").size(10.0).color(col(MUTED)));
                ui.label(&app.gpu.updated);
            });

            ui.add_space(6.0);
            ui.label(RichText::new("VRAM HISTORY").size(10.0).strong().color(col(MUTED)));
            sparkline(ui, &app.vram_history, PURPLE, 40.0);
            ui.label(RichText::new("GPU LOAD HISTORY").size(10.0).strong().color(col(MUTED)));
            sparkline(ui, &app.gpu_history, GREEN, 40.0);

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.add(colored_button("End process", RED)).clicked() {
                    if let Some(pid) = app.selected_pid {
                        app.confirm_end = Some(pid);
                    } else {
                        app.toast = Some(("Select a process first".to_string(), Instant::now()));
                    }
                }
                if ui.add(colored_button("Details", PURPLE)).clicked() {
                    if let Some(pid) = app.selected_pid {
                        app.request_details(pid);
                    } else {
                        app.toast = Some(("Select a process first".to_string(), Instant::now()));
                    }
                }
                ui.label(RichText::new(format!("{} processes", app.gpu.processes.len())).color(col(MUTED)));
            });

            ui.add_space(6.0);
            let query = app.search.to_lowercase();
            let mut rows: Vec<_> = app
                .gpu
                .processes
                .iter()
                .filter(|p| query.is_empty() || p.name.to_lowercase().contains(&query) || p.pid.to_string().contains(&query))
                .collect();
            let sort_col = app.sort_col;
            let sort_desc = app.sort_desc;
            rows.sort_by(|a, b| {
                let ordering = match sort_col {
                    SortCol::Pid => a.pid.cmp(&b.pid),
                    SortCol::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    SortCol::Vram => a.vram_mb.partial_cmp(&b.vram_mb).unwrap_or(std::cmp::Ordering::Equal),
                    SortCol::Gpu => a.gpu.partial_cmp(&b.gpu).unwrap_or(std::cmp::Ordering::Equal),
                };
                if sort_desc { ordering.reverse() } else { ordering }
            });

            ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                Grid::new("gpu_processes")
                    .num_columns(4)
                    .striped(true)
                    .min_col_width(70.0)
                    .show(ui, |ui| {
                        let headers = [
                            ("PID", SortCol::Pid),
                            ("PROCESS", SortCol::Name),
                            ("VRAM", SortCol::Vram),
                            ("GPU", SortCol::Gpu),
                        ];
                        for (label, column) in headers {
                            let active = app.sort_col == column;
                            let arrow = if active {
                                if app.sort_desc { " ▼" } else { " ▲" }
                            } else {
                                ""
                            };
                            let response = ui.label(
                                RichText::new(format!("{}{}", label, arrow))
                                    .strong()
                                    .color(if active { col(CYAN) } else { col(MUTED) }),
                            );
                            if response.clicked() {
                                if app.sort_col == column {
                                    app.sort_desc = !app.sort_desc;
                                } else {
                                    app.sort_col = column;
                                    app.sort_desc = true;
                                }
                            }
                        }
                        ui.end_row();

                        for process in rows.iter().take(60) {
                            let is_selected = app.selected_pid == Some(process.pid);
                            let pid_text = RichText::new(process.pid.to_string()).color(if is_selected { col(CYAN) } else { col(TEXT) });
                            if ui.label(pid_text).clicked() {
                                app.selected_pid = Some(process.pid);
                            }
                            if ui.label(&process.name).clicked() {
                                app.selected_pid = Some(process.pid);
                            }
                            let status = if process.gpu >= 50.0 {
                                "HIGH GPU"
                            } else if process.vram_mb >= 1024.0 {
                                "HIGH VRAM"
                            } else {
                                "ACTIVE"
                            };
                            let vram_color = if process.vram_mb >= 1024.0 { col(ORANGE) } else { col(TEXT) };
                            ui.label(RichText::new(format!("{:.0} MB", process.vram_mb)).color(vram_color));
                            ui.label(RichText::new(format!("{:.1}% {}", process.gpu, status)).color(col(MUTED)));
                            ui.end_row();
                        }
                    });
            });
        });
}

fn process_panel(app: &mut MemReductApp, ui: &mut Ui) {
    Frame::NONE
        .fill(col(CARD))
        .stroke(Stroke::new(1.0, col(BORDER)))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("PROCESS MANAGER")
                        .size(15.0)
                        .strong()
                        .color(col(CYAN)),
                );
                ui.label(
                    RichText::new(format!(
                        "CPU {:.1}%  ·  {} cores  ·  {} processes  ·  {}",
                        app.cpu.total,
                        app.cpu.core_count,
                        app.cpu.processes.len(),
                        app.cpu.updated
                    ))
                    .color(col(MUTED)),
                );
                if ui.add(colored_button("Full view", BLUE)).clicked() {
                    app.process_full_view = true;
                }
            });
            ui.separator();
            process_content(app, ui, "cpu_processes_main", false);
        });
}

/// Shared process table, used inline and in the resizable full-view window.
fn process_content(app: &mut MemReductApp, ui: &mut Ui, grid_id: &'static str, fill: bool) {
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::singleline(&mut app.proc_search)
                        .hint_text("Search process or PID...")
                        .desired_width(220.0),
                );
                if ui.add(colored_button("Refresh", BLUE)).clicked() {
                    app.toast = Some(("Refreshing process data...".to_string(), Instant::now()));
                }
                let pause_text = if app.paused { "Resume" } else { "Pause" };
                if ui.add(colored_button(pause_text, ORANGE)).clicked() {
                    app.paused = !app.paused;
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("CPU HISTORY").size(10.0).strong().color(col(MUTED)));
            sparkline(ui, &app.cpu_history, CYAN, 40.0);

            ui.add_space(6.0);
            ui.label(RichText::new("PER CORE").size(10.0).strong().color(col(MUTED)));
            ui.horizontal_wrapped(|ui| {
                for (index, load) in app.cpu.core_loads.iter().enumerate() {
                    let color = if *load >= 80.0 {
                        col(RED)
                    } else if *load >= 40.0 {
                        col(ORANGE)
                    } else {
                        col(GREEN)
                    };
                    ui.allocate_ui_with_layout(
                        Vec2::new(66.0, 34.0),
                        Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.label(
                                RichText::new(format!("C{} {:.0}%", index, load))
                                    .color(color)
                                    .size(10.0),
                            );
                            ui.add(
                                ProgressBar::new((*load / 100.0) as f32)
                                    .desired_width(60.0)
                                    .fill(color),
                            );
                        },
                    );
                }
            });

            ui.add_space(8.0);
            let selected = app.cpu_selected_pid;
            let affinity = app
                .cpu
                .processes
                .iter()
                .find(|p| Some(p.pid) == selected)
                .map(|p| p.affinity)
                .unwrap_or(0);
            let core_count = app.cpu.core_count;
            ui.horizontal(|ui| {
                if ui.add(colored_button("End process", RED)).clicked() {
                    match selected {
                        Some(pid) => app.cpu_confirm_end = Some(pid),
                        None => {
                            app.toast = Some(("Select a process first".to_string(), Instant::now()))
                        }
                    }
                }
                if ui.add(colored_button("Suspend", ORANGE)).clicked() {
                    if let Some(pid) = selected {
                        app.spawn_action(pid, ProcessAction::Suspend);
                    }
                }
                if ui.add(colored_button("Resume", GREEN)).clicked() {
                    if let Some(pid) = selected {
                        app.spawn_action(pid, ProcessAction::Resume);
                    }
                }
                if ui.add(colored_button("Details", PURPLE)).clicked() {
                    if let Some(pid) = selected {
                        app.request_details(pid);
                    }
                }
                if ui.add(colored_button("Efficiency", GREEN)).clicked() {
                    app.open_efficiency(false);
                }
                if ui.add(colored_button("Restore", MUTED)).clicked() {
                    app.open_efficiency(true);
                }
                if ui.add(colored_button("Trim WS", BLUE)).clicked() {
                    if let Some(pid) = selected {
                        app.spawn_action(pid, ProcessAction::Trim);
                    }
                }
                if ui.add(colored_button("Exclude", ORANGE)).clicked() {
                    app.toggle_exclude();
                }
                ui.menu_button("Priority", |ui| {
                    for (name, class) in PRIORITY_CLASSES {
                        if ui.button(*name).clicked() {
                            if let Some(pid) = selected {
                                app.spawn_action(pid, ProcessAction::Priority(*class));
                            }
                            ui.close();
                        }
                    }
                });
                ui.menu_button("Affinity", |ui| {
                    if ui.button("All processors").clicked() {
                        if let Some(pid) = selected {
                            app.spawn_action(
                                pid,
                                ProcessAction::Affinity(cpu::all_cores_mask(core_count)),
                            );
                        }
                        ui.close();
                    }
                    ui.separator();
                    let limit = core_count.min(usize::BITS as usize);
                    for core in 0..limit {
                        let bit = 1usize << core;
                        let mut enabled = affinity & bit != 0;
                        if ui.checkbox(&mut enabled, format!("Core {}", core)).changed()
                            && affinity != 0
                        {
                            if let Some(pid) = selected {
                                let mask = if enabled {
                                    affinity | bit
                                } else {
                                    affinity & !bit
                                };
                                app.spawn_action(pid, ProcessAction::Affinity(mask));
                            }
                        }
                    }
                });
                match selected {
                    Some(pid) => ui.label(
                        RichText::new(format!("Selected PID {}", pid)).color(col(CYAN)),
                    ),
                    None => ui.label(RichText::new("No process selected").color(col(MUTED))),
                };
            });
            ui.add_space(8.0);

            // Owned rows keep the table independent of the snapshot receiver.
            let query = app.proc_search.to_lowercase();
            let mut rows: Vec<_> = app
                .cpu
                .processes
                .iter()
                .filter(|p| {
                    query.is_empty()
                        || p.name.to_lowercase().contains(&query)
                        || p.pid.to_string().contains(&query)
                })
                .cloned()
                .collect();
            let sort_col = app.proc_sort;
            let sort_desc = app.proc_sort_desc;
            rows.sort_by(|a, b| {
                let ordering = match sort_col {
                    ProcSort::Pid => a.pid.cmp(&b.pid),
                    ProcSort::Parent => a.parent_pid.cmp(&b.parent_pid),
                    ProcSort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    ProcSort::Cpu => a.cpu.partial_cmp(&b.cpu).unwrap_or(std::cmp::Ordering::Equal),
                    ProcSort::WorkingSet => a
                        .working_set_mb
                        .partial_cmp(&b.working_set_mb)
                        .unwrap_or(std::cmp::Ordering::Equal),
                    ProcSort::Private => a
                        .private_mb
                        .partial_cmp(&b.private_mb)
                        .unwrap_or(std::cmp::Ordering::Equal),
                    ProcSort::Threads => a.threads.cmp(&b.threads),
                    ProcSort::Handles => a.handles.cmp(&b.handles),
                    ProcSort::Priority => a.priority.cmp(&b.priority),
                };
                if sort_desc {
                    ordering.reverse()
                } else {
                    ordering
                }
            });

            let mut area = ScrollArea::vertical();
            if !fill {
                area = area.max_height(620.0);
            }
            area.show(ui, |ui| {
                Grid::new(grid_id)
                    .num_columns(9)
                    .striped(true)
                    .min_col_width(62.0)
                    .show(ui, |ui| {
                        let headers = [
                            ("PID", ProcSort::Pid),
                            ("PPID", ProcSort::Parent),
                            ("PROCESS", ProcSort::Name),
                            ("CPU %", ProcSort::Cpu),
                            ("WORKING SET", ProcSort::WorkingSet),
                            ("PRIVATE", ProcSort::Private),
                            ("THREADS", ProcSort::Threads),
                            ("HANDLES", ProcSort::Handles),
                            ("PRIORITY", ProcSort::Priority),
                        ];
                        for (label, column) in headers {
                            let active = app.proc_sort == column;
                            let arrow = if active {
                                if app.proc_sort_desc { " ▼" } else { " ▲" }
                            } else {
                                ""
                            };
                            let response = ui.label(
                                RichText::new(format!("{}{}", label, arrow))
                                    .strong()
                                    .color(if active { col(CYAN) } else { col(MUTED) }),
                            );
                            if response.clicked() {
                                if app.proc_sort == column {
                                    app.proc_sort_desc = !app.proc_sort_desc;
                                } else {
                                    app.proc_sort = column;
                                    app.proc_sort_desc = true;
                                }
                            }
                        }
                        ui.end_row();

                        for process in rows.iter() {
                            let is_selected = app.cpu_selected_pid == Some(process.pid);
                            let text_color = if is_selected { col(CYAN) } else { col(TEXT) };
                            if ui.label(RichText::new(process.pid.to_string()).color(text_color)).clicked() {
                                app.cpu_selected_pid = Some(process.pid);
                            }
                            ui.label(RichText::new(process.parent_pid.to_string()).color(col(MUTED)));
                            if ui.label(RichText::new(&process.name).color(text_color)).clicked() {
                                app.cpu_selected_pid = Some(process.pid);
                            }
                            let cpu_color = if process.cpu >= 50.0 {
                                col(RED)
                            } else if process.cpu >= 10.0 {
                                col(ORANGE)
                            } else {
                                col(TEXT)
                            };
                            ui.label(RichText::new(format!("{:.2}", process.cpu)).color(cpu_color));
                            ui.label(format!("{:.1} MB", process.working_set_mb));
                            ui.label(format!("{:.1} MB", process.private_mb));
                            ui.label(process.threads.to_string());
                            ui.label(process.handles.to_string());
                            ui.label(cpu::priority_name(process.priority));
                            ui.end_row();
                        }
                    });
            });
}

fn rammap_panel(app: &mut MemReductApp, ui: &mut Ui) {
    Frame::NONE
        .fill(col(CARD))
        .stroke(Stroke::new(1.0, col(BORDER)))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("RAMMAP — MEMORY LISTS")
                        .size(15.0)
                        .strong()
                        .color(col(PURPLE)),
                );
                ui.label(
                    RichText::new(format!(
                        "Page size {} bytes  ·  updated {}",
                        format_bytes(app.ram.page_size), app.ram.updated
                    ))
                    .color(col(MUTED)),
                );
            });
            ui.separator();

            if !app.ram.available {
                ui.label(
                    RichText::new("Memory list query failed - run as administrator.")
                        .color(col(ORANGE)),
                );
            }

            let ram = app.ram.clone();
            let total = app.memory.total_bytes;
            let rows = [
                ("Zeroed page list", ram.zeroed, CYAN, "Pages wiped and ready for immediate reuse"),
                ("Free page list", ram.free, GREEN, "Pages not assigned to any list yet"),
                ("Standby list (cached files)", ram.standby(), BLUE, "File data cached in RAM; purging frees it but drops the cache"),
                ("Modified list (dirty pages)", ram.modified, ORANGE, "Pages that must be written to disk before they can be freed"),
                ("Modified no-write", ram.modified_no_write, PURPLE, "Dirty pages excluded from write-back"),
                ("Modified pagefile", ram.modified_pagefile, RED, "Modified pages backed by the paging file"),
                ("Repurposed since boot", ram.repurposed(), MUTED, "Cumulative count of standby pages repurposed since boot"),
                ("Bad pages", ram.bad, RED, "Pages marked as defective by the memory controller"),
            ];

            Grid::new("ram_lists")
                .num_columns(4)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    for (label, pages, accent, tip) in rows {
                        let bytes = pages * ram.page_size;
                        let fraction = if total > 0 {
                            (bytes as f64 / total as f64).clamp(0.0, 1.0) as f32
                        } else {
                            0.0
                        };
                        ui.label(RichText::new(label).color(col(TEXT)))
                            .on_hover_text(tip);
                        ui.label(RichText::new(format!("{} pages", pages)).color(col(MUTED)));
                        ui.label(
                            RichText::new(format!("{:.1} MB", ram.bytes(pages)))
                                .color(col(accent))
                                .strong(),
                        );
                        ui.add(
                            ProgressBar::new(fraction)
                                .desired_width(160.0)
                                .fill(col(accent)),
                        );
                        ui.end_row();
                    }
                });

            ui.add_space(10.0);
            ui.label(RichText::new("STANDBY BY PRIORITY").size(10.0).strong().color(col(MUTED)));
            ui.horizontal_wrapped(|ui| {
                for (priority, pages) in ram.standby_priority.iter().enumerate() {
                    ui.label(
                        RichText::new(format!("P{} {:.0} MB", priority, ram.bytes(*pages)))
                            .color(col(BLUE)),
                    );
                }
            });
            ui.add_space(10.0);
            ui.label(
                RichText::new("STANDBY CLEANUP")
                    .size(11.0)
                    .strong()
                    .color(col(BLUE)),
            );
            ui.horizontal(|ui| {
                if ui.add(colored_button("Purge standby list", BLUE)).clicked() {
                    app.request_clean_mask(REDUCT_STANDBYLIST);
                }
                if ui.add(colored_button("Purge low-priority standby", ORANGE)).clicked() {
                    app.request_clean_mask(REDUCT_STANDBYPRIORITY0LIST);
                }
                ui.label(
                    RichText::new(format!(
                        "Cached file pages: {:.0} MB",
                        ram.bytes(ram.standby())
                    ))
                    .color(col(MUTED)),
                );
            });
            ui.add_space(10.0);
            ui.label(RichText::new("PURGE ACTIONS").size(11.0).strong().color(col(MUTED)));
            ui.label(
                RichText::new("These actions use the same Native API calls as the memory cleaner and need administrator rights.")
                    .color(col(MUTED))
                    .size(11.0),
            );
            ui.add_space(4.0);

            Grid::new("ram_purge").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                for (label, tip, mask) in PURGE_ACTIONS {
                    let response = ui.add(colored_button(label, PURPLE)).on_hover_text(*tip);
                    if response.clicked() {
                        app.request_clean_mask(*mask);
                    }
                }
            });

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui
                    .add(colored_button("Clean cache + memory (everything)", GREEN))
                    .clicked()
                {
                    app.request_clean_mask(REDUCT_MASK_ALL);
                }
                if ui.add(colored_button("Smart clean", CYAN)).clicked() {
                    app.smart_clean();
                }
            });

            ui.add_space(10.0);
            let result_text = app
                .last_result
                .as_ref()
                .map(|r| r.summary())
                .unwrap_or_else(|| "No purge performed yet".to_string());
            ui.label(RichText::new(result_text).color(col(MUTED)).size(11.0));
        });
}

fn dialogs(app: &mut MemReductApp, ctx: &Context) {
    if let Some(pid) = app.confirm_end {
        let mut open = true;
        Window::new("End process")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(format!("End process tree for PID {}?", pid));
                ui.horizontal(|ui| {
                    if ui.add(colored_button("Confirm", RED)).clicked() {
                        let _ = end_process(pid);
                        app.confirm_end = None;
                    }
                    if ui.button("Cancel").clicked() {
                        app.confirm_end = None;
                    }
                });
            });
        if !open {
            app.confirm_end = None;
        }
    }

    if let Some(pid) = app.cpu_confirm_end {
        let mut open = true;
        Window::new("End process")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(format!("Terminate PID {}? Unsaved data may be lost.", pid));
                ui.horizontal(|ui| {
                    if ui.add(colored_button("Confirm", RED)).clicked() {
                        app.spawn_action(pid, ProcessAction::Terminate);
                        app.cpu_confirm_end = None;
                    }
                    if ui.button("Cancel").clicked() {
                        app.cpu_confirm_end = None;
                    }
                });
            });
        if !open {
            app.cpu_confirm_end = None;
        }
    }

    if app.process_full_view {
        let mut open = true;
        Window::new("Process manager - full view")
            .open(&mut open)
            .default_size((1500.0, 900.0))
            .min_size((900.0, 520.0))
            .show(ctx, |ui| {
                process_content(app, ui, "cpu_processes_full", true);
            });
        if !open {
            app.process_full_view = false;
        }
    }

    if let Some(pid) = app.efficiency_target {
        let mut open = true;
        let name = app
            .cpu
            .processes
            .iter()
            .find(|p| p.pid == pid)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let before = app.efficiency_before;
        let preview_power = app.efficiency_set_power;
        let preview_power_on = app.efficiency_power_on;
        let preview_io = app.efficiency_set_io;
        let preview_io_low = app.efficiency_io_low;

        let power_before = match before {
            Some(state) if state.available => {
                if state.power_throttled { "Limited" } else { "Normal" }
            }
            _ => "Unknown",
        };
        let io_before = match before {
            Some(state) if state.available => cpu::io_priority_name(state.io_priority),
            _ => "Unknown",
        };

        Window::new(format!("Efficiency settings - {} ({})", name, pid))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(RichText::new("Preview - select exactly what to change:").strong());
                ui.add_space(4.0);
                ui.checkbox(&mut app.efficiency_set_power, "CPU boost (power throttling)");
                let power_after = if preview_power {
                    if preview_power_on { "Limited (efficiency mode)" } else { "Normal" }
                } else {
                    "Unchanged"
                };
                ui.label(
                    RichText::new(format!("    {}  ->  {}", power_before, power_after))
                        .color(col(MUTED)),
                );
                ui.checkbox(&mut app.efficiency_set_io, "Disk / I/O priority");
                let io_after = if preview_io {
                    if preview_io_low { "Low" } else { "Normal" }
                } else {
                    "Unchanged"
                };
                ui.label(
                    RichText::new(format!("    {}  ->  {}", io_before, io_after))
                        .color(col(MUTED)),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "Both changes are reversible with the Restore button. Requires Windows 10 1809+.",
                    )
                    .color(col(MUTED))
                    .size(11.0),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add(colored_button("Apply", GREEN)).clicked() {
                        app.spawn_action(
                            pid,
                            ProcessAction::Efficiency(cpu::EfficiencyConfig {
                                set_power: app.efficiency_set_power,
                                power_on: app.efficiency_power_on,
                                set_io: app.efficiency_set_io,
                                io_low: app.efficiency_io_low,
                            }),
                        );
                        app.efficiency_target = None;
                    }
                    if ui.button("Cancel").clicked() {
                        app.efficiency_target = None;
                    }
                });
            });
        if !open {
            app.efficiency_target = None;
        }
    }

    if app.detail_pid.is_some() {
        let mut open = true;
        let pid = app.detail_pid.unwrap();
        Window::new(format!("Process Details - {}", pid))
            .open(&mut open)
            .default_size((700.0, 500.0))
            .show(ctx, |ui| {
                ScrollArea::both().show(ui, |ui| {
                    ui.add(TextEdit::multiline(&mut app.detail_text).desired_rows(24).font(egui::TextStyle::Monospace));
                });
            });
        if !open {
            app.detail_pid = None;
        }
    }
}

impl eframe::App for MemReductApp {
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        Self::set_theme(ctx);
        self.poll_channels();

        if self.stop.load(Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        ctx.request_repaint_after(Duration::from_millis(250));
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(col(BG)))
            .show(ui, |ui| {
                ScrollArea::vertical().show(ui, |ui| {
                    header(self, ui);
                    cards(self, ui);
                    ui.add_space(6.0);
                    ui.columns(2, |columns| {
                        memory_panel(self, &mut columns[0]);
                        gpu_panel(self, &mut columns[1]);
                    });
                    ui.add_space(12.0);
                    rammap_panel(self, ui);
                    ui.add_space(12.0);
                    process_panel(self, ui);
                    ui.add_space(12.0);
                    if let Some((message, at)) = &self.toast {
                        if at.elapsed() < Duration::from_secs(3) {
                            ui.label(RichText::new(message.clone()).color(col(GREEN)).strong());
                        } else {
                            self.toast = None;
                        }
                    }
                    ui.add_space(8.0);
                    ui.separator();
                    ui.label(
                        RichText::new(format!(
                            "Uptime {}  ·  CPU/process data {}  ·  memory lists {}",
                            uptime_string(),
                            self.cpu.updated,
                            self.ram.updated
                        ))
                        .color(col(MUTED))
                        .size(10.0),
                    );
                    ui.add_space(4.0);
                });
            });

        dialogs(self, &ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Launch the graphical application. Must be called from an elevated process.
pub fn run() {
    let config = Arc::new(Mutex::new(Config::load()));
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Mem Reduct — Memory & GPU Manager")
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([1000.0, 650.0]),
        ..Default::default()
    };

    if let Err(error) = eframe::run_native(
        "Mem Reduct",
        options,
        Box::new(move |_cc| Ok(Box::new(MemReductApp::new(config.clone())))),
    ) {
        eprintln!("GUI error: {}", error);
    }
}
