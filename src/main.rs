#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod codec;
mod ops;
mod theme;

use eframe::egui::{self, RichText};
use ops::{Job, Task};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

const TABS: [&str; 6] = ["Resize & Snap", "Sort by ratio", "Duplicates", "Convert to PNG", "Live Photo", "Saturation"];

enum Event {
    Log(String),
    Progress(usize, usize),
    Done,
}

struct App {
    tab: usize,
    /// Input and output folder of each tool.
    folders: [[String; 2]; 6],
    max_edge: u32,
    multiple: u32,
    recursive: bool,
    dry_sort: bool,
    dry_dupes: bool,
    delete: [bool; 2],
    saturation: i32,
    workers: usize,
    cores: usize,
    log: Vec<String>,
    progress: (usize, usize),
    stop: Arc<AtomicBool>,
    events: Option<Receiver<Event>>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install(&cc.egui_ctx);
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        Self {
            tab: 0,
            folders: Default::default(),
            max_edge: 1920,
            multiple: 64,
            recursive: true,
            dry_sort: false,
            dry_dupes: true,
            delete: [false; 2],
            saturation: 0,
            workers: cores.saturating_sub(2).max(2).min(cores),
            cores,
            log: Vec::new(),
            progress: (0, 0),
            stop: Default::default(),
            events: None,
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        let task = match self.tab {
            0 => Task::Resize { max_edge: self.max_edge, multiple: self.multiple },
            1 => Task::Sort { recursive: self.recursive, dry: self.dry_sort },
            2 => Task::Duplicates { dry: self.dry_dupes },
            3 => Task::Convert { delete: self.delete[0] },
            4 => Task::LivePhoto { delete: self.delete[1] },
            _ => Task::Saturation { value: self.saturation },
        };
        let [input, output] = self.folders[self.tab].clone().map(|f| PathBuf::from(f.trim()));
        let (tx, rx) = channel();
        self.events = Some(rx);
        self.progress = (0, 0);
        self.stop = Default::default();
        let (stop, workers, ctx) = (self.stop.clone(), self.workers, ctx.clone());
        self.log.push(format!("--- {} ---", TABS[self.tab].to_uppercase()));
        std::thread::spawn(move || {
            let send = |event| {
                let _ = tx.send(event);
                ctx.request_repaint();
            };
            // The sender is shared by the worker threads.
            let shared = std::sync::Mutex::new(send);
            let log = |line| (shared.lock().unwrap())(Event::Log(line));
            let progress = |d, t| (shared.lock().unwrap())(Event::Progress(d, t));
            let job = Job { log: &log, progress: &progress, stop: &stop };
            let result = rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|pool| pool.install(|| ops::run(&task, &input, &output, &job)));
            if let Err(e) = result {
                log(format!("ERROR: {e:#}"));
            }
            (shared.lock().unwrap())(Event::Done);
        });
    }

    fn folder(ui: &mut egui::Ui, label: &str, value: &mut String) {
        ui.horizontal(|ui| {
            ui.add_sized([130.0, 30.0], egui::Label::new(label));
            // The button first, from the right, so that it is never pushed out.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Browse…").clicked() {
                    if let Some(folder) = rfd::FileDialog::new().set_directory(Path::new(value.as_str())).pick_folder() {
                        *value = folder.to_string_lossy().to_string();
                    }
                }
                let width = ui.available_width();
                ui.add(egui::TextEdit::singleline(value).desired_width(width).margin(egui::Margin::symmetric(8, 6)));
            });
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        let [input, output] = &mut self.folders[self.tab];
        Self::folder(ui, "Input folder", input);
        if self.tab != 2 {
            Self::folder(ui, if self.tab == 1 { "Output (optional)" } else { "Output folder" }, output);
        }
        match self.tab {
            0 => {
                ui.horizontal(|ui| {
                    ui.label("Max long edge");
                    ui.add(egui::DragValue::new(&mut self.max_edge).range(64..=16384).suffix(" px"));
                    ui.label("Snap to multiple of");
                    ui.add(egui::DragValue::new(&mut self.multiple).range(1..=512));
                });
                ui.label(RichText::new("All results go into the output folder, without subfolders.").color(theme::MUTED));
            }
            1 => {
                ui.checkbox(&mut self.recursive, "Include subfolders");
                ui.checkbox(&mut self.dry_sort, "Dry run: simulate, move nothing");
            }
            2 => {
                ui.checkbox(&mut self.dry_dupes, "Dry run: list duplicates only, delete nothing");
            }
            3 => {
                ui.checkbox(&mut self.delete[0], "Delete the original after a successful conversion");
            }
            4 => {
                ui.checkbox(&mut self.delete[1], "Delete the .mov after a successful extraction");
            }
            _ => {
                ui.add(egui::Slider::new(&mut self.saturation, -100..=200).text("Saturation (-100 grey, 0 original)"));
            }
        }
        if self.tab != 1 {
            ui.add(egui::Slider::new(&mut self.workers, 1..=self.cores).text("Parallel workers"));
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let mut finished = false;
        for event in self.events.iter().flat_map(|rx| rx.try_iter()) {
            match event {
                Event::Log(line) => self.log.push(line),
                Event::Progress(done, total) => self.progress = (done.max(self.progress.0), total),
                Event::Done => finished = true,
            }
        }
        if finished {
            self.events = None;
        }
        let over = self.log.len().saturating_sub(5000);
        self.log.drain(..over);
        let running = self.events.is_some();
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("SD IMAGE").font(theme::black(24.0)).color(theme::MUTED));
                ui.label(RichText::new("TOOLKIT").font(theme::black(24.0)).color(theme::YELLOW));
            });
            ui.add_enabled_ui(!running, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (n, tab) in TABS.iter().enumerate() {
                        ui.selectable_value(&mut self.tab, n, *tab);
                    }
                });
                ui.separator();
                self.settings(ui);
            });
            ui.horizontal(|ui| {
                if ui.add_enabled(!running, theme::primary("START")).clicked() {
                    self.start(ctx);
                }
                if ui.add_enabled(running, egui::Button::new("Stop")).clicked() {
                    self.stop.store(true, Ordering::Relaxed);
                }
                let (done, total) = self.progress;
                if total > 0 {
                    ui.add(egui::ProgressBar::new(done as f32 / total as f32).text(format!("{done} / {total}")));
                }
            });
            ui.add_space(6.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("ACTIVITY").font(theme::black(15.0)).color(theme::YELLOW));
                if ui.small_button("Copy").clicked() {
                    ui.ctx().copy_text(self.log.join("\n"));
                }
                if ui.small_button("Clear").clicked() {
                    self.log.clear();
                }
            });
            let row = ui.text_style_height(&egui::TextStyle::Monospace);
            egui::ScrollArea::both().auto_shrink(false).stick_to_bottom(true).show_rows(ui, row, self.log.len(), |ui, seen| {
                for line in &self.log[seen] {
                    ui.add(egui::Label::new(RichText::new(line).monospace()).extend());
                }
            });
        });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([960.0, 760.0]).with_min_inner_size([760.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native("SD Image Toolkit", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
