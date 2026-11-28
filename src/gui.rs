//! Interactive plot window with plotms-style controls, zoom and pan.
//!
//! The selected samples are loaded into memory once. Every zoom or pan
//! re-bins them into the visible pixels on a background thread (in parallel),
//! while the previous image is stretched to the new view so interaction never
//! waits on the re-binning.

use crate::axis::{AXIS_NAMES, Axis};
use crate::datacol::DATACOLUMN_NAMES;
use crate::color::{ColorBy, viridis_lut};
use crate::{PlotRequest, Progress, Samples, plot};
use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions, Vec2};
use egui_plot::{CoordinatesFormatter, Corner, GridMark, Plot, PlotBounds, PlotImage, PlotPoint};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Open the window, pre-filled from `req`, and plot it right away.
pub fn run(req: PlotRequest) -> anyhow::Result<()> {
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
            let mut app = App { form: req, loading: None, shown: None, status: String::new(), error: None };
            app.start_load(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// A view of the data: plot bounds plus the pixel size to bin into.
#[derive(Clone, Copy, PartialEq, Debug)]
struct View {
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

/// Re-bins on a background thread. Only the latest requested view is
/// computed; older requests that piled up meanwhile are skipped.
struct Binner {
    tx: mpsc::Sender<View>,
    out: Arc<Mutex<Option<Binned>>>,
}

impl Binner {
    fn new(samples: Arc<Samples>, ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel::<View>();
        let out = Arc::new(Mutex::new(None));
        let result = out.clone();
        thread::spawn(move || {
            while let Ok(mut v) = rx.recv() {
                while let Ok(newer) = rx.try_recv() {
                    v = newer;
                }
                let t0 = Instant::now();
                let grid = samples.bin(v.x, v.y, v.w, v.h);
                let rgba = plot::colorize(grid, (samples.xaxis, v.x), (samples.yaxis, v.y), &samples.color);
                let image = ColorImage::from_rgba_unmultiplied([v.w, v.h], rgba.as_flattened());
                *result.lock().unwrap() = Some(Binned { view: v, image, millis: t0.elapsed().as_secs_f64() * 1e3 });
                ctx.request_repaint();
            }
        });
        Binner { tx, out }
    }
}

struct Loading {
    progress: Arc<Progress>,
    rx: mpsc::Receiver<anyhow::Result<Samples>>,
    started: Instant,
}

/// Loaded data and its current on-screen image.
struct Shown {
    samples: Arc<Samples>,
    binner: Binner,
    texture: Option<(TextureHandle, View)>,
    requested: Option<View>,
    reset_view: bool,
    load_secs: f64,
    bin_millis: f64,
}

struct App {
    form: PlotRequest,
    loading: Option<Loading>,
    shown: Option<Shown>,
    status: String,
    error: Option<String>,
}

impl App {
    fn start_load(&mut self, ctx: &egui::Context) {
        let req = self.form.clone();
        let progress = Arc::new(Progress::default());
        let (tx, rx) = mpsc::channel();
        let (p, ctx) = (progress.clone(), ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(Samples::load(&req, Some(&p)));
            ctx.request_repaint();
        });
        self.loading = Some(Loading { progress, rx, started: Instant::now() });
        self.error = None;
    }

    /// Pick up finished loads and re-binned images.
    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(l) = &self.loading {
            match l.rx.try_recv() {
                Ok(Ok(samples)) => {
                    let samples = Arc::new(samples);
                    self.shown = Some(Shown {
                        binner: Binner::new(samples.clone(), ctx.clone()),
                        samples,
                        texture: None,
                        requested: None,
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
        if let Some(s) = &mut self.shown
            && let Some(b) = s.binner.out.lock().unwrap().take()
        {
            s.bin_millis = b.millis;
            match &mut s.texture {
                Some((tex, view)) => {
                    tex.set(b.image, TextureOptions::NEAREST);
                    *view = b.view;
                }
                None => s.texture = Some((ctx.load_texture("density", b.image, TextureOptions::NEAREST), b.view)),
            }
        }
        if let Some(s) = &self.shown {
            self.status = format!(
                "{} samples · loaded in {:.1} s · re-binned in {:.0} ms",
                group_digits(s.samples.len()),
                s.load_secs,
                s.bin_millis
            );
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
        ui.horizontal(|ui| {
            let plot_clicked = ui.add_enabled(self.loading.is_none(), egui::Button::new("Plot")).clicked();
            if plot_clicked || (self.loading.is_none() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                self.start_load(ui.ctx());
            }
            if ui.add_enabled(self.shown.is_some(), egui::Button::new("Reset zoom")).clicked()
                && let Some(s) = &mut self.shown
            {
                s.reset_view = true;
            }
        });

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
        let (full_x, full_y) = samples.padded_ranges();
        let full = PlotBounds::from_min_max([full_x.0, full_y.0], [full_x.1, full_y.1]);
        ui.vertical_centered(|ui| ui.heading(&samples.title));

        let (xfmt, yfmt) = (plot::formatter(samples.xaxis), plot::formatter(samples.yaxis));
        let (xhover, yhover) = (plot::formatter(samples.xaxis), plot::formatter(samples.yaxis));
        let reset = std::mem::take(&mut s.reset_view);
        let texture = s.texture.as_ref().map(|(t, v)| (t.id(), *v));
        let view = Plot::new("density")
            .x_axis_label(&samples.xlabel)
            .y_axis_label(&samples.ylabel)
            .x_axis_formatter(move |m: GridMark, _| xfmt(&m.value))
            .y_axis_formatter(move |m: GridMark, _| yfmt(&m.value))
            .coordinates_formatter(
                Corner::LeftBottom,
                CoordinatesFormatter::new(move |p, _| format!("x: {}\ny: {}", xhover(&p.x), yhover(&p.y))),
            )
            .show_grid(false)
            .allow_scroll(false) // the wheel zooms instead (below)
            .allow_double_click_reset(false) // resets to the image, not the data
            .show(ui, |pui| {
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
                    x: (b.min()[0], b.max()[0]),
                    y: (b.min()[1], b.max()[1]),
                    w: px.width().round() as usize,
                    h: px.height().round() as usize,
                }
            })
            .inner;

        if view.w > 0 && view.h > 0 && view.x.1 > view.x.0 && view.y.1 > view.y.0 && s.requested != Some(view) {
            let _ = s.binner.tx.send(view);
            s.requested = Some(view);
        }
    }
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
