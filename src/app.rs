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

use crate::clean::{clean_memory, CleanResult, CleanSource, REDUCT_MASK_ALL};
use crate::config::Config;
use crate::gpu::{end_process, collect, GpuSnapshot};
use crate::memory::{get_memory_info, MemoryInfo};
use crate::tray::{spawn as spawn_tray, TrayCmd, TrayUpdate};
use crate::util::{format_bytes, to_wide, unix_seconds};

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

// ---------------------------------------------------------------------------
// Worker threads
// ---------------------------------------------------------------------------

fn spawn_workers(
    config: Arc<Mutex<Config>>,
    details_tx: Sender<(u32, String)>,
) -> (
    Receiver<GpuSnapshot>,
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

    // Cleanup worker - the UI thread never runs NtSetSystemInformation.
    let (clean_tx, clean_rx): (Sender<CleanReq>, Receiver<CleanReq>) = channel();
    let (result_tx, result_rx) = channel();
    let clean_stop = stop.clone();
    thread::spawn(move || {
        while !clean_stop.load(Ordering::Relaxed) {
            match clean_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(req) => {
                    let result = clean_memory(req.mask, req.source);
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

            if due {
                let mask = auto_config.lock().unwrap().effective_auto_mask();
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
    (gpu_rx, result_rx, clean_tx, stop)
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
    result_rx: Receiver<CleanResult>,
    details_rx: Receiver<(u32, String)>,

    memory: MemoryInfo,
    gpu: GpuSnapshot,
    mem_history: VecDeque<f64>,
    gpu_history: VecDeque<f64>,
    vram_history: VecDeque<f64>,
    last_result: Option<CleanResult>,
    toast: Option<(String, Instant)>,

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
    balloon: bool,
    sound: bool,
    warning: u32,
    danger: u32,

    next_update: Instant,
}

impl MemReductApp {
    fn new(config: Arc<Mutex<Config>>) -> Self {
        let (details_tx, details_rx) = channel();
        let (gpu_rx, result_rx, clean_tx, stop) = spawn_workers(config.clone(), details_tx.clone());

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
            result_rx,
            details_rx,
            memory: get_memory_info(),
            gpu: GpuSnapshot::default(),
            mem_history: VecDeque::new(),
            gpu_history: VecDeque::new(),
            vram_history: VecDeque::new(),
            last_result: None,
            toast: None,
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
            balloon: settings.5,
            sound: settings.6,
            warning: settings.7,
            danger: settings.8,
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
        cfg.set_bool("BalloonCleanResults", self.balloon);
        cfg.set_bool("IsNotificationsSound", self.sound);
        cfg.set_u32("TrayLevelWarning", self.warning);
        cfg.set_u32("TrayLevelDanger", self.danger);
        let _ = cfg.save();
    }

    fn request_clean(&mut self, all: bool) {
        let mask = if all {
            REDUCT_MASK_ALL
        } else {
            self.config.lock().unwrap().reduct_mask()
        };
        if self.clean_tx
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

    fn poll_channels(&mut self) {
        while let Ok(snap) = self.gpu_rx.try_recv() {
            if !self.paused {
                self.gpu = snap;
                push(&mut self.gpu_history, self.gpu.stats.load, HISTORY);
                push(&mut self.vram_history, self.gpu.stats.used_mb, HISTORY);
            }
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

fn card(ui: &mut Ui, title: &str, value: &str, accent: (u8, u8, u8), width: f32, height: f32) {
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
                    ui.label(RichText::new(value).color(col(accent)).size(19.0).strong());
                });
        },
    );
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
    let width = (ui.available_width() - 5.0 * 10.0) / 6.0;
    let width = width.max(150.0);

    ui.horizontal_wrapped(|ui| {
        card(
            ui,
            "PHYSICAL MEMORY",
            &format!("{} ({:.0}%)", format_bytes(mem.used_bytes), mem.percent),
            CYAN,
            width,
            82.0,
        );
        card(
            ui,
            "SYSTEM CACHE",
            &format!("{} ({:.0}%)", format_bytes(mem.cache_current), mem.cache_percent),
            BLUE,
            width,
            82.0,
        );
        if stats.available {
            card(
                ui,
                "VRAM",
                &format!("{:.1} / {:.1} GB", stats.used_mb / 1024.0, stats.total_mb / 1024.0),
                PURPLE,
                width,
                82.0,
            );
            card(ui, "GPU LOAD", &format!("{:.0}%", stats.load), GREEN, width, 82.0);
            card(ui, "TEMPERATURE", &format!("{:.0}°C", stats.temp), ORANGE, width, 82.0);
            card(
                ui,
                "POWER",
                &format!("{:.0} / {:.0} W", stats.power, stats.power_limit),
                RED,
                width,
                82.0,
            );
        } else {
            card(ui, "VRAM", "--", PURPLE, width, 82.0);
            card(ui, "GPU LOAD", "--", GREEN, width, 82.0);
            card(ui, "TEMPERATURE", "--", ORANGE, width, 82.0);
            card(ui, "POWER", "--", RED, width, 82.0);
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
            ui.checkbox(&mut app.balloon, "Balloon clean results");
            ui.checkbox(&mut app.sound, "Notification sound");
            ui.add(egui::Slider::new(&mut app.warning, 0..=100).text("Warning level"));
            ui.add(egui::Slider::new(&mut app.danger, 0..=100).text("Danger level"));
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
                        app.detail_pid = Some(pid);
                        app.detail_text = "Loading...".to_string();
                        let tx = app.details_tx.clone();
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
                    if let Some((message, at)) = &self.toast {
                        if at.elapsed() < Duration::from_secs(3) {
                            ui.label(RichText::new(message.clone()).color(col(GREEN)).strong());
                        } else {
                            self.toast = None;
                        }
                    }
                    ui.add_space(8.0);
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
