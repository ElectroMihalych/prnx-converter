//! Графический интерфейс PRNX Конвертера на egui/eframe.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{Color32, FontFamily, FontId, RichText};

use crate::converter::{convert_file, ALL_FORMATS};
use crate::prnx_core::Now;

const FORMAT_LABELS: [&str; 6] = [
    "PDF — для печати и просмотра",
    "HTML — автономная веб-страница",
    "DOCX — Microsoft Word",
    "XLSX — Microsoft Excel",
    "CSV — таблицы (разделитель ;)",
    "TXT — простой текст",
];

const DEFAULT_FLAGS: [bool; 6] = [true, true, true, true, false, false];

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutMode {
    Near,
    Folder,
}

enum WorkerMsg {
    Log(String),
    Done {
        created: usize,
        errors: usize,
        last_dir: Option<PathBuf>,
        elapsed: f64,
    },
}

fn read_system_font(names: &[&str]) -> Option<Vec<u8>> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(windir) = std::env::var("WINDIR") {
        dirs.push(PathBuf::from(windir).join("Fonts"));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("Microsoft").join("Windows").join("Fonts"));
    }
    dirs.push(PathBuf::from(r"C:\Windows\Fonts"));
    dirs.push(PathBuf::from("/usr/share/fonts/truetype/dejavu"));
    dirs.push(PathBuf::from("/usr/share/fonts/truetype/liberation"));
    dirs.push(PathBuf::from("/usr/share/fonts/truetype/freefont"));
    dirs.push(PathBuf::from("/System/Library/Fonts/Supplemental"));
    dirs.push(PathBuf::from("/Library/Fonts"));
    for dir in dirs {
        for name in names {
            if let Ok(bytes) = fs::read(dir.join(name)) {
                if !bytes.is_empty() {
                    return Some(bytes);
                }
            }
        }
    }
    None
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let regular = read_system_font(&[
        "segoeui.ttf",
        "arial.ttf",
        "DejaVuSans.ttf",
        "LiberationSans-Regular.ttf",
        "FreeSans.ttf",
    ]);
    let bold = read_system_font(&[
        "segoeuib.ttf",
        "arialbd.ttf",
        "DejaVuSans-Bold.ttf",
        "LiberationSans-Bold.ttf",
        "FreeSansBold.ttf",
    ]);
    let mono = read_system_font(&[
        "consola.ttf",
        "cour.ttf",
        "DejaVuSansMono.ttf",
        "LiberationMono-Regular.ttf",
        "FreeMono.ttf",
    ]);

    let default_prop = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    if let Some(bytes) = &regular {
        fonts
            .font_data
            .insert("cyr_regular".to_string(), egui::FontData::from_owned(bytes.clone()));
    }
    if let Some(bytes) = &bold {
        fonts
            .font_data
            .insert("cyr_bold".to_string(), egui::FontData::from_owned(bytes.clone()));
    }
    if let Some(bytes) = &mono {
        fonts
            .font_data
            .insert("cyr_mono".to_string(), egui::FontData::from_owned(bytes.clone()));
    }

    if regular.is_some() {
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "cyr_regular".to_string());
    }
    {
        let mono_fam = fonts.families.entry(FontFamily::Monospace).or_default();
        if mono.is_some() {
            mono_fam.insert(0, "cyr_mono".to_string());
        } else if regular.is_some() {
            mono_fam.insert(0, "cyr_regular".to_string());
        }
    }

    // Отдельное семейство для полужирных заголовков (кириллица + запасные шрифты egui).
    let mut bold_family: Vec<String> = Vec::new();
    if bold.is_some() {
        bold_family.push("cyr_bold".to_string());
    }
    if regular.is_some() {
        bold_family.push("cyr_regular".to_string());
    }
    bold_family.extend(default_prop);
    fonts
        .families
        .insert(FontFamily::Name("bold".into()), bold_family);

    ctx.set_fonts(fonts);
}

fn bold_text(size: f32, text: impl Into<String>) -> RichText {
    RichText::new(text.into()).font(FontId::new(size, FontFamily::Name("bold".into())))
}

fn expand_user(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~") {
        let home = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default();
        return format!("{}{}", home, rest);
    }
    path.to_string()
}

fn default_outdir() -> String {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    let desktop = PathBuf::from(&home).join("Desktop");
    if desktop.is_dir() {
        desktop.join("PRNX_результат").to_string_lossy().to_string()
    } else {
        PathBuf::from(&home).join("PRNX_результат").to_string_lossy().to_string()
    }
}

fn open_folder(dir: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer").arg(dir).spawn().map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(dir).spawn().map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(dir).spawn().map(|_| ())
    }
}

pub struct PrnxApp {
    files: Vec<String>,
    selected: HashSet<usize>,
    out_mode: OutMode,
    outdir: String,
    fmt_checks: [bool; 6],
    busy: bool,
    rx: Option<Receiver<WorkerMsg>>,
    last_out_dir: Option<PathBuf>,
    status: String,
    log: String,
    alert: Option<String>,
}

impl PrnxApp {
    fn new(cc: &eframe::CreationContext<'_>, prefill: Vec<String>) -> Self {
        install_fonts(&cc.egui_ctx);
        cc.egui_ctx.set_visuals(egui::Visuals::light());
        cc.egui_ctx.style_mut(|style| {
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(10.0, 5.0);
            style.visuals.selection.bg_fill = Color32::from_rgb(47, 125, 225);
        });
        let mut app = PrnxApp {
            files: Vec::new(),
            selected: HashSet::new(),
            out_mode: OutMode::Near,
            outdir: default_outdir(),
            fmt_checks: DEFAULT_FLAGS,
            busy: false,
            rx: None,
            last_out_dir: None,
            status: "Готово к работе".to_string(),
            log: String::new(),
            alert: None,
        };
        for f in prefill {
            app.add_path(&f);
        }
        app
    }

    fn push_log(&mut self, message: &str) {
        self.log.push_str(message);
        self.log.push('\n');
    }

    fn add_path(&mut self, path: &str) {
        let p = PathBuf::from(path);
        if !p.is_file() {
            return;
        }
        let norm = std::path::absolute(&p).unwrap_or(p);
        let s = norm.to_string_lossy().to_string();
        if !self.files.iter().any(|x| x == &s) {
            self.files.push(s);
        }
    }

    fn add_dialog(&mut self) {
        if let Some(paths) = rfd::FileDialog::new()
            .set_title("Выберите отчёты PRNX")
            .add_filter("Отчёты DevExpress PRNX", &["prnx"])
            .add_filter("Все файлы", &["*"])
            .pick_files()
        {
            for p in paths {
                self.add_path(&p.to_string_lossy());
            }
        }
    }

    fn choose_outdir(&mut self) {
        let mut dlg = rfd::FileDialog::new().set_title("Выберите папку для результатов");
        if Path::new(&self.outdir).is_dir() {
            dlg = dlg.set_directory(&self.outdir);
        }
        if let Some(dir) = dlg.pick_folder() {
            self.outdir = dir.to_string_lossy().to_string();
        }
    }

    fn remove_selected(&mut self) {
        if self.busy || self.selected.is_empty() {
            return;
        }
        let mut idxs: Vec<usize> = self.selected.drain().collect();
        idxs.sort_unstable();
        for idx in idxs.into_iter().rev() {
            if idx < self.files.len() {
                self.files.remove(idx);
            }
        }
    }

    fn clear_files(&mut self) {
        if self.busy {
            return;
        }
        self.files.clear();
        self.selected.clear();
    }

    fn start_convert(&mut self, ctx: &egui::Context) {
        if self.busy {
            return;
        }
        if self.files.is_empty() {
            self.alert = Some("Сначала добавьте файлы .prnx.".to_string());
            return;
        }
        let formats: Vec<String> = ALL_FORMATS
            .iter()
            .zip(self.fmt_checks.iter())
            .filter(|(_, &checked)| checked)
            .map(|(name, _)| name.to_string())
            .collect();
        if formats.is_empty() {
            self.alert = Some("Выберите хотя бы один формат.".to_string());
            return;
        }
        let out_dir: Option<PathBuf> = match self.out_mode {
            OutMode::Near => None,
            OutMode::Folder => {
                let txt = self.outdir.trim();
                if txt.is_empty() {
                    self.alert = Some("Укажите папку для сохранения результатов.".to_string());
                    return;
                }
                Some(PathBuf::from(expand_user(txt)))
            }
        };
        let files = self.files.clone();
        let ctx2 = ctx.clone();
        let (tx, rx) = mpsc::channel::<WorkerMsg>();
        self.rx = Some(rx);
        self.busy = true;
        self.alert = None;
        self.status = "Конвертация…".to_string();
        self.push_log(&"─".repeat(60));
        self.push_log(&format!(
            "Запуск: файлов {}, форматы: {}",
            files.len(),
            formats.join(", ")
        ));
        std::thread::spawn(move || {
            let mut total_created = 0usize;
            let mut total_errors = 0usize;
            let mut last_dir: Option<PathBuf> = None;
            let t0 = Instant::now();
            for f in files {
                let src = PathBuf::from(&f);
                let target = match &out_dir {
                    Some(d) => d.clone(),
                    None => src
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| p.to_path_buf())
                        .unwrap_or_else(|| PathBuf::from(".")),
                };
                let _ = tx.send(WorkerMsg::Log(format!("\nФайл: {}", src.display())));
                let tx_log = tx.clone();
                let res = convert_file(&src, &formats, Some(&target), &Now::local(), |m| {
                    let _ = tx_log.send(WorkerMsg::Log(m.to_string()));
                });
                match res {
                    Ok((created, errors)) => {
                        total_created += created.len();
                        total_errors += errors.len();
                        if let Some(last) = created.last() {
                            last_dir = Some(
                                last.parent()
                                    .filter(|p| !p.as_os_str().is_empty())
                                    .map(|p| p.to_path_buf())
                                    .unwrap_or_else(|| target.clone()),
                            );
                        }
                    }
                    Err(e) => {
                        total_errors += 1;
                        let _ = tx.send(WorkerMsg::Log(format!("  [ОШИБКА] {}", e)));
                    }
                }
            }
            let _ = tx.send(WorkerMsg::Done {
                created: total_created,
                errors: total_errors,
                last_dir,
                elapsed: t0.elapsed().as_secs_f64(),
            });
            ctx2.request_repaint();
        });
    }

    fn finish_done(
        &mut self,
        created: usize,
        errors: usize,
        last_dir: Option<PathBuf>,
        elapsed: f64,
    ) {
        self.busy = false;
        self.rx = None;
        if let Some(d) = last_dir {
            self.last_out_dir = Some(d);
        }
        self.status = format!(
            "Готово: создано файлов {}, ошибок {}, {:.2} с",
            created, errors, elapsed
        );
        self.push_log(&format!(
            "\nЗавершено за {:.2} с. Создано файлов: {}. Ошибок: {}.",
            elapsed, created, errors
        ));
        if errors > 0 && created == 0 {
            self.alert = Some("Не удалось сконвертировать файлы. Подробности — в журнале.".to_string());
        } else if errors > 0 {
            self.alert = Some("Часть форматов не удалась. Подробности — в журнале.".to_string());
        } else if created > 0 && self.out_mode == OutMode::Near && self.files.len() == 1 {
            if let Some(dir) = &self.last_out_dir {
                self.status = format!("Готово: {}", dir.display());
            }
        }
    }

    fn open_out_dir(&mut self) {
        if let Some(dir) = self.last_out_dir.clone() {
            if dir.exists() {
                if let Err(e) = open_folder(&dir) {
                    self.alert = Some(format!("Не удалось открыть папку: {}", e));
                }
            }
        }
    }

    fn poll_worker(&mut self) {
        let mut msgs: Vec<WorkerMsg> = Vec::new();
        if let Some(rx) = &self.rx {
            while let Ok(msg) = rx.try_recv() {
                msgs.push(msg);
            }
        }
        for msg in msgs {
            match msg {
                WorkerMsg::Log(line) => self.push_log(&line),
                WorkerMsg::Done { created, errors, last_dir, elapsed } => {
                    self.finish_done(created, errors, last_dir, elapsed);
                }
            }
        }
    }

    fn draw_files(&mut self, ui: &mut egui::Ui) {
        let mut add_clicked = false;
        let mut remove_clicked = false;
        let mut clear_clicked = false;
        let busy = self.busy;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(bold_text(15.0, "Файлы .prnx"));
            let total_w = ui.available_width();
            let btn_w = 200.0f32;
            let list_w = (total_w - btn_w - 12.0).max(240.0);
            let list_h = 132.0f32;
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(list_w, list_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(list_w);
                        egui::ScrollArea::vertical()
                            .id_salt("files_scroll")
                            .max_height(list_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if self.files.is_empty() {
                                    ui.weak("Файлы не выбраны. Нажмите «Добавить файлы…» или перетащите .prnx в окно.");
                                }
                                let mut clicked: Option<(usize, bool)> = None;
                                for (i, f) in self.files.iter().enumerate() {
                                    let selected = self.selected.contains(&i);
                                    let resp = ui.selectable_label(selected, f);
                                    if resp.clicked() {
                                        let multi = ui.input(|inp| {
                                            inp.modifiers.ctrl || inp.modifiers.shift || inp.modifiers.command
                                        });
                                        clicked = Some((i, multi));
                                    }
                                }
                                if let Some((i, multi)) = clicked {
                                    if multi {
                                        if !self.selected.remove(&i) {
                                            self.selected.insert(i);
                                        }
                                    } else {
                                        self.selected.clear();
                                        self.selected.insert(i);
                                    }
                                }
                            });
                    },
                );
                ui.vertical(|ui| {
                    ui.set_width(btn_w);
                    if ui
                        .add_enabled(
                            !busy,
                            egui::Button::new("Добавить файлы…").min_size(egui::vec2(btn_w, 28.0)),
                        )
                        .clicked()
                    {
                        add_clicked = true;
                    }
                    if ui
                        .add_enabled(
                            !busy && !self.selected.is_empty(),
                            egui::Button::new("Удалить выбранные").min_size(egui::vec2(btn_w, 28.0)),
                        )
                        .clicked()
                    {
                        remove_clicked = true;
                    }
                    if ui
                        .add_enabled(
                            !busy && !self.files.is_empty(),
                            egui::Button::new("Очистить список").min_size(egui::vec2(btn_w, 28.0)),
                        )
                        .clicked()
                    {
                        clear_clicked = true;
                    }
                    ui.add_space(4.0);
                    let count = if self.selected.is_empty() {
                        format!("Файлов: {}", self.files.len())
                    } else {
                        format!("Файлов: {}, выбрано: {}", self.files.len(), self.selected.len())
                    };
                    ui.weak(count);
                });
            });
        });
        if add_clicked {
            self.add_dialog();
        }
        if remove_clicked {
            self.remove_selected();
        }
        if clear_clicked {
            self.clear_files();
        }
    }

    fn draw_outdir(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy;
        let mut browse_clicked = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(bold_text(15.0, "Куда сохранять"));
            ui.radio_value(
                &mut self.out_mode,
                OutMode::Near,
                "Рядом с исходным файлом (в ту же папку)",
            );
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.out_mode, OutMode::Folder, "В отдельную папку:");
                let enabled = self.out_mode == OutMode::Folder && !busy;
                let w = (ui.available_width() - 100.0).max(140.0);
                ui.add_enabled(
                    enabled,
                    egui::TextEdit::singleline(&mut self.outdir).desired_width(w),
                );
                if ui.add_enabled(enabled, egui::Button::new("Обзор…")).clicked() {
                    browse_clicked = true;
                }
            });
        });
        if browse_clicked {
            self.choose_outdir();
        }
    }

    fn draw_formats(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(bold_text(15.0, "Форматы"));
            ui.columns(3, |cols| {
                for i in 0..ALL_FORMATS.len() {
                    let col = &mut cols[i % 3];
                    col.add_enabled(
                        !busy,
                        egui::Checkbox::new(&mut self.fmt_checks[i], FORMAT_LABELS[i]),
                    );
                }
            });
        });
    }

    fn draw_actions(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut convert_clicked = false;
        let mut open_clicked = false;
        let can_convert = !self.busy && !self.files.is_empty();
        let can_open = !self.busy && self.last_out_dir.is_some();
        let busy = self.busy;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    can_convert,
                    egui::Button::new(bold_text(15.0, "Конвертировать")),
                )
                .clicked()
            {
                convert_clicked = true;
            }
            if ui
                .add_enabled(can_open, egui::Button::new("Открыть папку с результатами"))
                .clicked()
            {
                open_clicked = true;
            }
            if busy {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spinner();
                });
            }
        });
        ui.label(RichText::new(&self.status).color(Color32::from_gray(70)));
        if convert_clicked {
            self.start_convert(ctx);
        }
        if open_clicked {
            self.open_out_dir();
        }
    }

    fn draw_log(&mut self, ui: &mut egui::Ui) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(bold_text(15.0, "Журнал"));
            let h = (ui.available_height() - 10.0).max(90.0);
            egui::ScrollArea::vertical()
                .id_salt("log_scroll")
                .max_height(h)
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if self.log.is_empty() {
                        ui.weak("Журнал пуст.");
                    } else {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&self.log).monospace().size(12.5),
                            )
                            .wrap(),
                        );
                    }
                });
        });
    }
}

impl eframe::App for PrnxApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Перетаскивание файлов .prnx в окно
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() && !self.busy {
            for p in dropped {
                let is_prnx = p
                    .extension()
                    .map(|e| e.to_string_lossy().eq_ignore_ascii_case("prnx"))
                    .unwrap_or(false);
                if is_prnx {
                    self.add_path(&p.to_string_lossy());
                }
            }
        }

        if self.busy {
            self.poll_worker();
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(2.0);
            ui.label(bold_text(22.0, "Конвертация отчётов DevExpress PRNX"));
            ui.label(
                RichText::new("Выберите файлы .prnx и форматы — программа сохранит результаты рядом с исходными файлами или в указанную папку.")
                    .color(Color32::from_gray(90)),
            );
            ui.add_space(4.0);
            self.draw_files(ui);
            self.draw_outdir(ui);
            self.draw_formats(ui);
            ui.add_space(4.0);
            self.draw_actions(ui, ctx);
            ui.add_space(2.0);
            self.draw_log(ui);
        });

        if !ctx.input(|i| i.raw.hovered_files.is_empty()) {
            egui::Area::new(egui::Id::new("drop_overlay"))
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.label(bold_text(18.0, "Отпустите файлы .prnx, чтобы добавить их в список"));
                    });
                });
        }

        if let Some(msg) = self.alert.clone() {
            egui::Window::new("PRNX Конвертер")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(340.0);
                    ui.add_space(8.0);
                    ui.label(msg);
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("ОК").clicked() {
                                self.alert = None;
                            }
                        });
                    });
                });
        }
    }
}

/// Запускает графический интерфейс. `prefill` — файлы, добавленные в список при старте.
pub fn run_gui(prefill: Vec<String>) -> Result<(), String> {
    let options = eframe::NativeOptions {
        centered: true,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 760.0])
            .with_min_inner_size([780.0, 640.0])
            .with_title("PRNX Конвертер")
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "PRNX Конвертер",
        options,
        Box::new(move |cc| Ok(Box::new(PrnxApp::new(cc, prefill)))),
    )
    .map_err(|e| e.to_string())
}
