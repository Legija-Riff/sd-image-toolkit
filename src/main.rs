#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod codec;
mod ops;
mod origin;
mod theme;

use eframe::egui::{self, RichText};
use ops::{Job, Task};
use origin::{Finding, PLATFORMS};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

const AI: usize = 6;
const TABS: [&str; 7] = ["Resize & Snap", "Sort by ratio", "Duplicates", "Convert to PNG", "Live Photo", "Saturation", "AI Origin"];

enum Event {
    Log(String),
    Progress(usize, usize),
    Found(Box<Finding>),
    Done,
}

struct App {
    tab: usize,
    /// Input and output folder of each tool.
    folders: [[String; 2]; 7],
    destinations: [String; 8],
    ocr: bool,
    heuristics: bool,
    online: bool,
    openai_key: String,
    unknown: bool,
    dry_move: bool,
    results: Vec<Finding>,
    details: Option<usize>,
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
            destinations: Default::default(),
            ocr: false,
            heuristics: false,
            online: false,
            // Taken from the environment if set there; never saved.
            openai_key: std::env::var("OPENAI_API_KEY").unwrap_or_default(),
            unknown: false,
            dry_move: true,
            results: Vec::new(),
            details: None,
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
        let scan = (self.tab == AI).then(|| origin::Options {
            ocr: self.ocr,
            heuristics: self.heuristics,
            openai_key: (self.online && !self.openai_key.trim().is_empty()).then(|| self.openai_key.trim().to_string()),
        });
        if scan.is_some() {
            self.results.clear();
            self.details = None;
        }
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
            let result = match scan {
                Some(options) => {
                    let found = |f| (shared.lock().unwrap())(Event::Found(Box::new(f)));
                    origin::scan(&input, &options, &job, &found)
                }
                None => rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|pool| pool.install(|| ops::run(&task, &input, &output, &job))),
            };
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

    fn origin_settings(&mut self, ui: &mut egui::Ui) {
        Self::folder(ui, "Source folder", &mut self.folders[AI][0]);
        ui.label(RichText::new("Destination folders (empty: those images stay where they are)").color(theme::MUTED));
        ui.columns(2, |columns| {
            for (n, (platform, value)) in PLATFORMS.iter().zip(&mut self.destinations).enumerate() {
                Self::folder(&mut columns[n % 2], platform, value);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.ocr, "OCR for visible Grok/Qwen marks (weak evidence)");
            ui.checkbox(&mut self.heuristics, "Heuristic guess (\"Suspected AI\", can be wrong)");
            ui.checkbox(&mut self.unknown, "Also move unknown files");
            ui.checkbox(&mut self.dry_move, "Dry run (preview only)");
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.online, "Check open files with OpenAI for SynthID (uploads them)")
                .on_hover_text("OpenAI's official check. It recognizes OpenAI images only. Only unknown and suspected files are sent.");
            ui.add_enabled(self.online, egui::TextEdit::singleline(&mut self.openai_key).password(true).hint_text("OpenAI API key").desired_width(260.0));
        });
    }

    fn move_images(&mut self) {
        let plan = match origin::plan(&self.results, &self.destinations, self.unknown) {
            Ok(plan) if !plan.is_empty() => plan,
            Ok(_) => return self.log.push("No files have a configured destination.".into()),
            Err(e) => return self.log.push(format!("ERROR: {e}")),
        };
        let what = if self.dry_move { "Dry run: files will NOT be changed." } else { "Files will be moved. Existing files are never overwritten." };
        let answer = rfd::MessageDialog::new()
            .set_title("Move images")
            .set_description(format!("{} file(s). {what}", plan.len()))
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show();
        if answer == rfd::MessageDialogResult::Ok {
            origin::carry_out(&mut self.results, &plan, self.dry_move, &mut self.log);
        }
    }

    fn export(&mut self) {
        let Some(file) = rfd::FileDialog::new().add_filter("CSV", &["csv"]).set_file_name("ai_image_scan_report.csv").save_file() else { return };
        match std::fs::write(&file, origin::csv(&self.results)) {
            Ok(()) => self.log.push(format!("Report saved: {}", file.display())),
            Err(e) => self.log.push(format!("ERROR: cannot save the report: {e}")),
        }
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        const WIDTHS: [f32; 5] = [85.0, 70.0, 260.0, 340.0, 220.0];
        let line = |ui: &mut egui::Ui, cells: [&str; 5], color: egui::Color32| {
            ui.horizontal(|ui| {
                let mut clicked = false;
                for (text, width) in cells.iter().zip(WIDTHS) {
                    let label = egui::Label::new(RichText::new(*text).color(color)).truncate().sense(egui::Sense::click());
                    clicked |= ui.add_sized([width, 20.0], label).on_hover_text(*text).clicked();
                }
                clicked
            })
            .inner
        };
        egui::ScrollArea::horizontal().id_salt("table").show(ui, |ui| {
            ui.vertical(|ui| {
                line(ui, ["Platform", "Evidence", "File (click for details)", "Why", "Status"], theme::YELLOW);
                egui::ScrollArea::vertical().id_salt("rows").auto_shrink(false).show_rows(ui, 20.0, self.results.len(), |ui, seen| {
                    for n in seen {
                        let r = &self.results[n];
                        let file = r.path.file_name().unwrap_or_default().to_string_lossy();
                        if line(ui, [PLATFORMS[r.platform], r.confidence, &file, &r.evidence, &r.status], egui::Color32::WHITE) {
                            self.details = Some(n);
                        }
                    }
                });
            });
        });
    }

    fn details_window(&mut self, ctx: &egui::Context) {
        let Some(r) = self.details.and_then(|n| self.results.get(n)) else { return };
        let mut open = true;
        egui::Window::new("Details").open(&mut open).default_size([800.0, 460.0]).show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.monospace(format!("File: {}\nPlatform: {}\nEvidence level: {}\nEvidence: {}\n\nMetadata:\n{}", r.path.display(), PLATFORMS[r.platform], r.confidence, r.evidence, r.metadata));
            });
        });
        if !open {
            self.details = None;
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        if self.tab == AI {
            return self.origin_settings(ui);
        }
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
                Event::Found(finding) => self.results.push(*finding),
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
                if ui.add_enabled(!running, theme::primary(if self.tab == AI { "SCAN" } else { "START" })).clicked() {
                    self.start(ctx);
                }
                if ui.add_enabled(running, egui::Button::new("Stop")).clicked() {
                    self.stop.store(true, Ordering::Relaxed);
                }
                if self.tab == AI {
                    let have = !running && !self.results.is_empty();
                    if ui.add_enabled(have, egui::Button::new("Move detected images")).clicked() {
                        self.move_images();
                    }
                    if ui.add_enabled(have, egui::Button::new("Export CSV")).clicked() {
                        self.export();
                    }
                    if ui.add_enabled(have, egui::Button::new("Clear results")).clicked() {
                        self.results.clear();
                        self.details = None;
                    }
                }
                let (done, total) = self.progress;
                if total > 0 {
                    ui.add(egui::ProgressBar::new(done as f32 / total as f32).text(format!("{done} / {total}")));
                }
            });
            ui.add_space(6.0);
        });
        if self.tab == AI {
            egui::TopBottomPanel::bottom("log").resizable(true).default_height(130.0).show(ctx, |ui| self.activity(ui));
            egui::CentralPanel::default().show(ctx, |ui| self.table(ui));
            self.details_window(ctx);
        } else {
            egui::CentralPanel::default().show(ctx, |ui| self.activity(ui));
        }
    }
}

impl App {
    fn activity(&mut self, ui: &mut egui::Ui) {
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
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 900.0]).with_min_inner_size([760.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native("SD Image Toolkit", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
