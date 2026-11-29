//! Interactive plot window with plotms-style controls, zoom and pan.
//!
//! The selected samples are loaded into memory once. Every zoom or pan
//! re-bins them into the visible pixels on a background thread (in parallel),
//! while the previous image is stretched to the new view so interaction never
//! waits on the re-binning. With iteration, each page shows a grid of panels.
//!
//! When there are too many samples for memory, each panel keeps a fine grid
//! of them instead. Views are resampled from that grid, and once a view is
//! zoomed in beyond its resolution (and stays put for a moment), the data is
//! re-read in the background to bin that view exactly.

use crate::axis::{AXIS_NAMES, Axis};
use crate::color::{ColorBy, viridis_lut};
use crate::datacol::DATACOLUMN_NAMES;
use crate::iter::{ITERAXIS_NAMES, IterArgs};
use crate::{BinView, PlotRequest, Progress, Samples, plot};
use eframe::egui::{self, Color32, ColorImage, Id, TextureHandle, TextureOptions, Vec2};
use egui_plot::{CoordinatesFormatter, Corner, GridMark, Plot, PlotBounds, PlotImage, PlotPoint};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Open the window, pre-filled from `req`, and plot it right away.
pub fn run(req: PlotRequest) -> anyhow::Result<()> {
    crate::enable_row_cache();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1400.0, 900.0]).with_title("rustyms"),
        ..Default::default()
    };
    eframe::run_native(
        "rustyms",
        options,
        Box::new(move |cc| {
            // Light, like the PNGs: the low end of the colormap is dark and
            // vanishes on a dark background.
            cc.egui_ctx.set_theme(egui::Theme::Light);
            let png_path = req.plotfile.to_string_lossy().into_owned();
            let mut app =
                App { form: req, loading: None, shown: None, status: String::new(), error: None, png_path, saving: None, saved: None };
            app.start_load(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// A view of one panel: which panel, its plot bounds, and the pixel size to bin into.
#[derive(Clone, Copy, PartialEq, Debug)]
struct View {
    panel: usize,
    x: (f64, f64),
    y: (f64, f64),
    w: usize,
    h: usize,
}

struct Binned {
    view: View,
    image: ColorImage,
    millis: f64,
}

/// Re-bins on a background thread, per on-screen slot. Only the latest
/// requested view of each slot is computed; older ones are skipped.
struct Binner {
    tx: mpsc::Sender<(usize, View)>,
    out: Arc<Mutex<HashMap<usize, Binned>>>,
    /// Views sent so far: a refine is cancelled when a new one arrives.
    sent: Arc<AtomicUsize>,
    /// Set while re-reading the data for zoomed-in views of binned panels.
    refining: Arc<AtomicBool>,
    refine_progress: Arc<Progress>,
    closed: Arc<AtomicBool>,
}

/// The "Save PNG" file name field.
const PNG_PATH_ID: &str = "rustyms-png-path";

/// How long views must stay unchanged before the data is re-read for them.
const REFINE_DELAY: Duration = Duration::from_millis(400);

impl Binner {
    fn new(samples: Arc<Samples>, ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel::<(usize, View)>();
        let b = Binner {
            tx,
            out: Arc::new(Mutex::new(HashMap::new())),
            sent: Arc::new(AtomicUsize::new(0)),
            refining: Arc::new(AtomicBool::new(false)),
            refine_progress: Arc::new(Progress::default()),
            closed: Arc::new(AtomicBool::new(false)),
        };
        let (out, sent, refining, progress, closed) =
            (b.out.clone(), b.sent.clone(), b.refining.clone(), b.refine_progress.clone(), b.closed.clone());
        let shown = samples.clone();
        let publish = move |slot: usize, v: View, grid, t0: Instant| {
            let rgba = plot::colorize(grid, (shown.xaxis, v.x), (shown.yaxis, v.y), &shown.color);
            let image = ColorImage::from_rgba_unmultiplied([v.w, v.h], rgba.as_flattened());
            let millis = t0.elapsed().as_secs_f64() * 1e3;
            out.lock().unwrap().insert(slot, Binned { view: v, image, millis });
            ctx.request_repaint();
        };
        thread::spawn(move || {
            // Views of binned panels that are zoomed in beyond their grids.
            let mut to_refine: HashMap<usize, View> = HashMap::new();
            loop {
                let next = if to_refine.is_empty() {
                    rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                } else {
                    rx.recv_timeout(REFINE_DELAY)
                };
                match next {
                    Ok((slot, v)) => {
                        let mut pending = HashMap::from([(slot, v)]);
                        while let Ok((slot, v)) = rx.try_recv() {
                            pending.insert(slot, v);
                        }
                        for (slot, v) in pending {
                            let t0 = Instant::now();
                            publish(slot, v, samples.bin(v.panel, v.x, v.y, v.w, v.h), t0);
                            if samples.needs_refine(v.panel, v.x, v.y, v.w, v.h) {
                                to_refine.insert(slot, v);
                            } else {
                                to_refine.remove(&slot);
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        // The views have settled: re-read the data for them.
                        let slots: Vec<(usize, View)> = to_refine.iter().map(|(&s, &v)| (s, v)).collect();
                        let views: Vec<(usize, BinView)> =
                            slots.iter().map(|(_, v)| (v.panel, BinView { x: v.x, y: v.y, w: v.w, h: v.h })).collect();
                        let start = sent.load(Ordering::Relaxed);
                        let stop = || sent.load(Ordering::Relaxed) != start || closed.load(Ordering::Relaxed);
                        progress.done.store(0, Ordering::Relaxed);
                        refining.store(true, Ordering::Relaxed);
                        let t0 = Instant::now();
                        match samples.refine(&views, Some(&progress), &stop) {
                            Ok(grids) => {
                                for ((slot, v), grid) in slots.into_iter().zip(grids) {
                                    publish(slot, v, grid, t0);
                                }
                                to_refine.clear();
                            }
                            Err(e) if e.is::<crate::reader::Cancelled>() => {}
                            Err(e) => {
                                eprintln!("re-reading the data failed: {e:#}");
                                to_refine.clear();
                            }
                        }
                        refining.store(false, Ordering::Relaxed);
                    }
                }
            }
        });
        b
    }

    fn request(&self, slot: usize, view: View) {
        self.sent.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send((slot, view));
    }
}

impl Drop for Binner {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
    }
}

struct Loading {
    req: PlotRequest,
    progress: Arc<Progress>,
    rx: mpsc::Receiver<anyhow::Result<Samples>>,
    started: Instant,
}

/// Loaded data and the on-screen images of the current page's panels.
struct Shown {
    /// The request the samples were loaded for (with the current layout).
    req: PlotRequest,
    samples: Arc<Samples>,
    binner: Binner,
    page: usize,
    /// Per slot on the page: latest image and the view it shows.
    textures: HashMap<usize, (TextureHandle, View)>,
    requested: HashMap<usize, View>,
    reset_view: bool,
    load_secs: f64,
    bin_millis: f64,
}

impl Shown {
    fn pages(&self) -> usize {
        self.samples.panels().len().div_ceil(self.samples.display().layout.per_page()).max(1)
    }

    fn go_to_page(&mut self, page: usize) {
        self.page = page;
        self.textures.clear();
        self.requested.clear();
        self.reset_view = true;
    }
}

struct App {
    form: PlotRequest,
    loading: Option<Loading>,
    shown: Option<Shown>,
    status: String,
    error: Option<String>,
    /// Where "Save PNG" writes, and the result of a save in progress.
    png_path: String,
    saving: Option<mpsc::Receiver<anyhow::Result<PathBuf>>>,
    saved: Option<Result<String, String>>,
}

impl App {
    /// Show the form's plot: narrowed from the loaded samples when it only
    /// selects fewer correlations or spws (no reading), otherwise loaded.
    /// Pressing Plot with nothing changed reloads.
    fn plot(&mut self, ctx: &egui::Context) {
        if let Some(s) = &self.shown
            && self.form != s.req
        {
            let t0 = Instant::now();
            if let Some(narrowed) = s.samples.narrowed(&self.form) {
                let samples = Arc::new(narrowed);
                let secs = t0.elapsed().as_secs_f64();
                self.shown = Some(Shown {
                    req: self.form.clone(),
                    binner: Binner::new(samples.clone(), ctx.clone()),
                    samples,
                    page: 0,
                    textures: HashMap::new(),
                    requested: HashMap::new(),
                    reset_view: true,
                    load_secs: secs,
                    bin_millis: 0.0,
                });
                self.error = None;
                return;
            }
        }
        self.start_load(ctx);
    }

    fn start_load(&mut self, ctx: &egui::Context) {
        let req = self.form.clone();
        let progress = Arc::new(Progress::default());
        let (tx, rx) = mpsc::channel();
        let (p, ctx) = (progress.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(Samples::load(&req, Some(&p)));
            ctx.request_repaint();
        });
        self.loading = Some(Loading { req: self.form.clone(), progress, rx, started: Instant::now() });
        self.error = None;
    }

    /// Save the current page's panels, as they're zoomed now, on a background
    /// thread (it may re-read the data for zoomed-in binned panels).
    fn start_save(&mut self, ctx: &egui::Context) {
        let Some(s) = &self.shown else { return };
        let first = s.page * s.samples.display().layout.per_page();
        let count = s.samples.display().layout.per_page().min(s.samples.panels().len().saturating_sub(first));
        let views: Vec<_> = (0..count)
            .map(|slot| match s.requested.get(&slot) {
                Some(v) => (first + slot, v.x, v.y),
                None => {
                    let (x, y) = s.samples.panel_ranges(first + slot);
                    (first + slot, x, y)
                }
            })
            .collect();
        let path = PathBuf::from(self.png_path.trim());
        let size = match (self.form.width, self.form.height) {
            (0, _) | (_, 0) => (1200, 800),
            wh => wh,
        };
        let (tx, rx) = mpsc::channel();
        let (samples, ctx) = (s.samples.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(samples.save_png(&path, size, &views).map(|_| path));
            ctx.request_repaint();
        });
        self.saving = Some(rx);
        self.saved = None;
    }

    /// Apply grid and selfscale changes to the shown plot right away when
    /// nothing else in the form changed: they don't need the data re-read.
    fn apply_display_changes(&mut self) {
        let Some(s) = &mut self.shown else { return };
        if self.form.iteration == s.req.iteration {
            return;
        }
        let mut same_data = self.form.clone();
        same_data.iteration = IterArgs { iteraxis: self.form.iteration.iteraxis.clone(), ..s.req.iteration.clone() };
        if same_data == s.req {
            s.samples.set_display(&self.form.iteration);
            s.req.iteration = self.form.iteration.clone();
            s.go_to_page(0);
        }
    }

    /// Pick up finished loads and re-binned images.
    fn poll(&mut self, ctx: &egui::Context) {
        self.apply_display_changes();
        if let Some(rx) = &self.saving {
            match rx.try_recv() {
                Ok(r) => {
                    self.saved = Some(r.map(|p| format!("Saved {}", p.display())).map_err(|e| format!("Saving the PNG failed: {e:#}")));
                    self.saving = None;
                }
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
                Err(mpsc::TryRecvError::Disconnected) => self.saving = None,
            }
        }
        if let Some(l) = &self.loading {
            match l.rx.try_recv() {
                Ok(Ok(samples)) => {
                    let samples = Arc::new(samples);
                    self.shown = Some(Shown {
                        req: l.req.clone(),
                        binner: Binner::new(samples.clone(), ctx.clone()),
                        samples,
                        page: 0,
                        textures: HashMap::new(),
                        requested: HashMap::new(),
                        reset_view: true,
                        load_secs: l.started.elapsed().as_secs_f64(),
                        bin_millis: 0.0,
                    });
                    self.loading = None;
                }
                Ok(Err(e)) => {
                    self.error = Some(format!("{e:#}"));
                    self.loading = None;
                }
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
                Err(mpsc::TryRecvError::Disconnected) => self.loading = None,
            }
        }
        if let Some(s) = &mut self.shown {
            let first = s.page * s.samples.display().layout.per_page();
            let results: Vec<(usize, Binned)> = s.binner.out.lock().unwrap().drain().collect();
            for (slot, b) in results {
                if b.view.panel != first + slot {
                    continue; // from a page that's no longer shown
                }
                s.bin_millis = b.millis;
                match s.textures.get_mut(&slot) {
                    Some((tex, view)) => {
                        tex.set(b.image, TextureOptions::NEAREST);
                        *view = b.view;
                    }
                    None => {
                        let tex = ctx.load_texture(format!("density{slot}"), b.image, TextureOptions::NEAREST);
                        s.textures.insert(slot, (tex, b.view));
                    }
                }
            }
            let panels = s.samples.panels().len();
            let panels = if panels > 1 { format!(" · {panels} panels") } else { String::new() };
            let binned = if s.samples.binned() { " (binned: too many for memory)" } else { "" };
            self.status = format!(
                "{} samples{binned}{panels} · loaded in {:.1} s · re-binned in {:.0} ms",
                group_digits(s.samples.len()),
                s.load_secs,
                s.bin_millis
            );
            let cached = crate::row_cache_bytes();
            if cached > 0 {
                self.status += &format!(" · {:.1} GB of raw data cached", cached as f64 / 1e9);
            }
            if s.binner.refining.load(Ordering::Relaxed) {
                let p = &s.binner.refine_progress;
                let (done, total) = (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed).max(1));
                self.status += &format!(" · re-reading the data for this view… {:.0}%", 100.0 * done as f64 / total as f64);
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        let f = &mut self.form;
        ui.heading("rustyms");
        ui.add_space(4.0);
        ui.label("MeasurementSet");
        let mut vis = f.vis.display().to_string();
        if ui.add(egui::TextEdit::singleline(&mut vis).desired_width(f32::INFINITY)).changed() {
            f.vis = vis.into();
        }

        ui.separator();
        ui.strong("Axes");
        egui::Grid::new("axes").num_columns(2).show(ui, |ui| {
            for (label, axis, dc) in [("X", &mut f.xaxis, &mut f.xdatacolumn), ("Y", &mut f.yaxis, &mut f.ydatacolumn)] {
                ui.label(format!("{label} axis"));
                combo(ui, &format!("{label}axis"), axis, &AXIS_NAMES);
                ui.end_row();
                let uses_vis = Axis::parse(axis).is_ok_and(Axis::uses_vis);
                ui.label(format!("{label} column"));
                ui.add_enabled_ui(uses_vis, |ui| combo(ui, &format!("{label}dc"), dc, &DATACOLUMN_NAMES));
                ui.end_row();
            }
            ui.label("Color by");
            if f.coloraxis.trim().is_empty() {
                f.coloraxis = "none".into();
            }
            let choices: Vec<&str> = std::iter::once("none").chain(AXIS_NAMES).collect();
            combo(ui, "coloraxis", &mut f.coloraxis, &choices);
            ui.end_row();
        });
        ui.small("A visibility color axis (amp, phase, …) uses the Y column.");

        ui.separator();
        ui.strong("Data selection");
        let s = &mut f.selection;
        egui::Grid::new("selection").num_columns(2).show(ui, |ui| {
            for (label, value) in [
                ("field", &mut s.field),
                ("spw", &mut s.spw),
                ("timerange", &mut s.timerange),
                ("uvrange", &mut s.uvrange),
                ("antenna", &mut s.antenna),
                ("scan", &mut s.scan),
                ("correlation", &mut s.correlation),
                ("array", &mut s.array),
                ("observation", &mut s.observation),
                ("intent", &mut s.intent),
                ("feed", &mut s.feed),
            ] {
                ui.label(label);
                ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY));
                ui.end_row();
            }
        });

        ui.separator();
        ui.strong("Averaging");
        let a = &mut f.averaging;
        egui::Grid::new("averaging").num_columns(2).show(ui, |ui| {
            ui.label("time (s)");
            ui.add(egui::TextEdit::singleline(&mut a.avgtime).desired_width(f32::INFINITY));
            ui.end_row();
            ui.label("channels");
            ui.add(egui::TextEdit::singleline(&mut a.avgchannel).desired_width(f32::INFINITY));
            ui.end_row();
        });
        ui.horizontal_wrapped(|ui| {
            let timed = !a.avgtime.trim().is_empty();
            ui.add_enabled(timed, egui::Checkbox::new(&mut a.avgscan, "across scans"));
            ui.add_enabled(timed, egui::Checkbox::new(&mut a.avgfield, "across fields"));
            ui.checkbox(&mut a.avgspw, "across spws");
            ui.checkbox(&mut a.scalar, "scalar");
        });

        ui.separator();
        ui.strong("Iteration");
        let it = &mut f.iteration;
        if it.iteraxis.trim().is_empty() {
            it.iteraxis = "none".into();
        }
        egui::Grid::new("iteration").num_columns(2).show(ui, |ui| {
            ui.label("iterate over");
            let choices: Vec<&str> = std::iter::once("none").chain(ITERAXIS_NAMES).collect();
            combo(ui, "iteraxis", &mut it.iteraxis, &choices);
            ui.end_row();
            ui.label("grid");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut it.gridrows).range(1..=8).suffix(" rows"));
                ui.add(egui::DragValue::new(&mut it.gridcols).range(1..=8).suffix(" cols"));
            });
            ui.end_row();
        });
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut it.xselfscale, "same x range");
            ui.checkbox(&mut it.yselfscale, "same y range");
            ui.add_enabled(it.xselfscale, egui::Checkbox::new(&mut it.xsharedaxis, "shared x axis"));
            ui.add_enabled(it.yselfscale, egui::Checkbox::new(&mut it.ysharedaxis, "shared y axis"));
        });

        ui.separator();
        ui.horizontal(|ui| {
            let plot_clicked = ui.add_enabled(self.loading.is_none(), egui::Button::new("Plot")).clicked();
            // Enter plots, unless it's confirming the PNG file name.
            let enter = ui.input(|i| i.key_pressed(egui::Key::Enter)) && !ui.memory(|m| m.has_focus(Id::unique(PNG_PATH_ID)));
            if plot_clicked || (self.loading.is_none() && enter) {
                self.plot(ui.ctx());
            }
            if ui.add_enabled(self.shown.is_some(), egui::Button::new("Reset zoom")).clicked()
                && let Some(s) = &mut self.shown
            {
                s.reset_view = true;
            }
        });
        ui.horizontal(|ui| {
            let can_save = self.shown.is_some() && self.saving.is_none();
            let clicked = ui.add_enabled(can_save, egui::Button::new("Save PNG")).on_hover_text("Save the current page's view as a PNG").clicked();
            let path = ui.add(egui::TextEdit::singleline(&mut self.png_path).id(Id::unique(PNG_PATH_ID)).desired_width(f32::INFINITY));
            let entered = path.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if can_save && (clicked || entered) {
                self.start_save(ui.ctx());
            }
        });
        match (&self.saving, &self.saved) {
            (Some(_), _) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Saving PNG…");
                });
            }
            (None, Some(Ok(msg))) => {
                ui.label(msg);
            }
            (None, Some(Err(e))) => {
                ui.colored_label(Color32::from_rgb(220, 60, 60), e);
            }
            (None, None) => {}
        }

        if let Some(l) = &self.loading {
            let (done, total) = (l.progress.done.load(Ordering::Relaxed), l.progress.total.load(Ordering::Relaxed));
            let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
            let stage = if l.progress.sorting.load(Ordering::Relaxed) { "Sorting samples" } else { "Reading" };
            let secs = l.started.elapsed().as_secs_f64();
            ui.add(egui::ProgressBar::new(frac).text(format!("{stage}… {:.0}% · {secs:.0} s", frac * 100.0)));
        } else if !self.status.is_empty() {
            ui.label(&self.status);
        }
        if let Some(e) = &self.error {
            ui.colored_label(Color32::from_rgb(220, 60, 60), e);
        }
        if let Some(s) = &self.shown {
            legend(ui, &s.samples.color);
            for w in &s.samples.warnings {
                ui.colored_label(Color32::from_rgb(220, 160, 30), format!("warning: {w}"));
            }
        }

        ui.separator();
        ui.small("Scroll: zoom · Drag: pan · Right-drag: box zoom · Double-click: reset · Enter: plot");
    }

    fn plot_area(&mut self, ui: &mut egui::Ui) {
        let Some(s) = &mut self.shown else {
            ui.centered_and_justified(|ui| ui.label(if self.loading.is_some() { "Loading…" } else { "Nothing plotted" }));
            return;
        };
        let samples = s.samples.clone();
        ui.vertical_centered(|ui| ui.heading(&samples.title));
        if samples.iterating {
            let pages = s.pages();
            ui.horizontal(|ui| {
                if ui.add_enabled(s.page > 0, egui::Button::new("◀ Prev")).clicked() {
                    s.go_to_page(s.page - 1);
                }
                ui.label(format!("Page {} of {pages}", s.page + 1));
                if ui.add_enabled(s.page + 1 < pages, egui::Button::new("Next ▶")).clicked() {
                    s.go_to_page(s.page + 1);
                }
            });
        }

        let display = samples.display();
        let layout = display.layout;
        let first = s.page * layout.per_page();
        let count = layout.per_page().min(samples.panels().len().saturating_sub(first));
        let reset = std::mem::take(&mut s.reset_view);
        let spacing = ui.spacing().item_spacing;
        let avail = ui.available_size();
        let cell = Vec2::new(
            (avail.x - spacing.x * (layout.cols - 1) as f32) / layout.cols as f32,
            (avail.y - spacing.y * (layout.rows - 1) as f32) / layout.rows as f32,
        );
        // Linked axes keep self-scaled panels zoomed together.
        let link = (samples.iterating && (display.xselfscale || display.yselfscale))
            .then(|| (Id::unique(("rustyms-link", s.page, layout.rows, layout.cols)), [display.xselfscale, display.yselfscale]));
        let mut views = Vec::new();
        for row in 0..layout.rows {
            ui.horizontal(|ui| {
                for col in 0..layout.cols {
                    let slot = row * layout.cols + col;
                    if slot >= count {
                        ui.allocate_space(cell);
                        continue;
                    }
                    let texture = s.textures.get(&slot).map(|(t, v)| (t.id(), *v));
                    ui.allocate_ui(cell, |ui| {
                        ui.set_min_size(cell);
                        ui.vertical(|ui| {
                            let panel = first + slot;
                            if samples.iterating {
                                ui.vertical_centered(|ui| ui.strong(&samples.panels()[panel].label));
                            }
                            let size = Vec2::new(cell.x, ui.available_height());
                            let axes = layout.shows_axes(slot, count);
                            views.push((slot, panel_plot(ui, &samples, panel, slot, size, axes, link, texture, reset)));
                        });
                    });
                }
            });
        }
        for (slot, view) in views {
            if view.w > 0 && view.h > 0 && view.x.1 > view.x.0 && view.y.1 > view.y.0 && s.requested.get(&slot) != Some(&view) {
                s.binner.request(slot, view);
                s.requested.insert(slot, view);
            }
        }
    }
}

/// One panel's plot. Returns the view it currently shows.
#[allow(clippy::too_many_arguments)]
fn panel_plot(
    ui: &mut egui::Ui,
    samples: &Samples,
    panel: usize,
    slot: usize,
    size: Vec2,
    (show_x, show_y): (bool, bool),
    link: Option<(Id, [bool; 2])>,
    texture: Option<(egui::TextureId, View)>,
    reset: bool,
) -> View {
    let (full_x, full_y) = samples.panel_ranges(panel);
    let full = PlotBounds::from_min_max([full_x.0, full_y.0], [full_x.1, full_y.1]);
    let (xfmt, yfmt) = (plot::formatter(samples.xaxis), plot::formatter(samples.yaxis));
    let (xhover, yhover) = (plot::formatter(samples.xaxis), plot::formatter(samples.yaxis));
    let mut p = Plot::new(("density", slot))
        .width(size.x)
        .height(size.y)
        .x_axis_formatter(move |m: GridMark, _| xfmt(&m.value))
        .y_axis_formatter(move |m: GridMark, _| yfmt(&m.value))
        .coordinates_formatter(
            Corner::LeftBottom,
            CoordinatesFormatter::new(move |p, _| format!("x: {}\ny: {}", xhover(&p.x), yhover(&p.y))),
        )
        .show_axes([show_x, show_y])
        .show_grid(false)
        .allow_scroll(false) // the wheel zooms instead (below)
        .allow_double_click_reset(false); // would reset to the image, not the data
    if show_x {
        p = p.x_axis_label(&samples.xlabel);
    }
    if show_y {
        p = p.y_axis_label(&samples.ylabel);
    }
    if let Some((id, axes)) = link {
        p = p.link_axis(id, axes);
    }
    p.show(ui, |pui| {
        let response = pui.response().clone();
        if reset || response.double_clicked() {
            pui.set_plot_bounds(full);
        }
        let scroll = pui.ctx().input(|i| i.smooth_scroll_delta.y);
        if response.hovered() && scroll != 0.0 {
            pui.zoom_bounds_around_hovered(Vec2::splat((scroll * 0.003).exp()));
        }
        if let Some((id, v)) = texture {
            let center = PlotPoint::new((v.x.0 + v.x.1) / 2.0, (v.y.0 + v.y.1) / 2.0);
            let size = Vec2::new((v.x.1 - v.x.0) as f32, (v.y.1 - v.y.0) as f32);
            pui.image(PlotImage::new("density", id, center, size));
        }
        let b = pui.plot_bounds();
        let px = *pui.transform().frame() * pui.ctx().pixels_per_point();
        View {
            panel,
            x: (b.min()[0], b.max()[0]),
            y: (b.min()[1], b.max()[1]),
            w: px.width().round() as usize,
            h: px.height().round() as usize,
        }
    })
    .inner
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll(ui.ctx());
        egui::Panel::left("controls").default_size(320.0).resizable(true).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.controls(ui));
        });
        egui::CentralPanel::default_margins().show(ui, |ui| self.plot_area(ui));
    }
}

/// Colorbar or category swatches for the current color axis.
fn legend(ui: &mut egui::Ui, color: &ColorBy) {
    let swatch = |ui: &mut egui::Ui, c: [u8; 3]| {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(12.0), egui::Sense::hover());
        ui.painter().rect_filled(r, 2.0, Color32::from_rgb(c[0], c[1], c[2]));
    };
    match color {
        ColorBy::Density => {}
        ColorBy::Continuous { axis, label, range } => {
            ui.separator();
            ui.strong(label);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width().min(260.0), 14.0), egui::Sense::hover());
            let lut = viridis_lut();
            let n = 64;
            for i in 0..n {
                let c = lut[i * 255 / (n - 1)];
                let x0 = rect.left() + rect.width() * i as f32 / n as f32;
                let seg = egui::Rect::from_min_max(egui::pos2(x0, rect.top()), egui::pos2(x0 + rect.width() / n as f32 + 0.5, rect.bottom()));
                ui.painter().rect_filled(seg, 0.0, Color32::from_rgb(c[0], c[1], c[2]));
            }
            let fmt = plot::formatter(*axis);
            ui.horizontal(|ui| {
                ui.label(fmt(&range.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(fmt(&range.1)));
            });
        }
        ColorBy::Categorical { label, values, .. } => {
            ui.separator();
            ui.strong(label);
            const MAX: usize = 40;
            for (v, name) in values.iter().take(MAX) {
                ui.horizontal(|ui| {
                    swatch(ui, color.category_color(*v));
                    ui.label(name);
                });
            }
            if values.len() > MAX {
                ui.label(format!("… {} more", values.len() - MAX));
            }
        }
    }
}

fn combo(ui: &mut egui::Ui, id: &str, value: &mut String, choices: &[&str]) {
    egui::ComboBox::from_id_salt(id).selected_text(value.as_str()).width(170.0).show_ui(ui, |ui| {
        for &c in choices {
            ui.selectable_value(value, c.to_string(), c);
        }
    });
}

/// 258785280 -> "258,785,280"
fn group_digits(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
