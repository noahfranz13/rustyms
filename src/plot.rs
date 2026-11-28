//! Render a binned plot with labeled axes (and a color legend) to a PNG.

use crate::axis::Axis;
use crate::color::{ColorBy, Grid, viridis_lut};
use crate::ms::{corr_name, mjd_sec_to_date_time};
use anyhow::{Context, Result, anyhow};
use plotters::prelude::*;
use std::path::Path;
use std::sync::OnceLock;

const FONTS: [&str; 2] =
    ["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSans.ttf"];

/// Width of the legend strip beside the plot when there's a color axis.
const LEGEND_WIDTH: u32 = 190;

pub struct AxisFrame {
    pub axis: Axis,
    pub label: String,
    pub range: (f64, f64),
}

/// Draw the frame, then call `fill(width, height)` for the binned grid of the
/// plotting area (row 0 at the top) and draw it colored by `color`.
pub fn render(
    path: &Path,
    size: (u32, u32),
    title: &str,
    x: &AxisFrame,
    y: &AxisFrame,
    color: &ColorBy,
    fill: impl FnOnce(u32, u32) -> Result<Grid>,
) -> Result<()> {
    register_font()?;
    let root = BitMapBackend::new(path, size).into_drawing_area();
    root.fill(&WHITE)?;
    let (main, legend) = match color {
        ColorBy::Density => (root.clone(), None),
        _ => {
            let (m, l) = root.split_horizontally(size.0.saturating_sub(LEGEND_WIDTH));
            (m, Some(l))
        }
    };
    let mut chart = ChartBuilder::on(&main)
        .caption(title, ("sans-serif", 20))
        .margin(15)
        .x_label_area_size(50)
        .y_label_area_size(80)
        .build_cartesian_2d(x.range.0..x.range.1, y.range.0..y.range.1)?;
    let (xfmt, yfmt) = (formatter(x.axis), formatter(y.axis));
    chart
        .configure_mesh()
        .disable_mesh()
        .x_desc(&x.label)
        .y_desc(&y.label)
        .x_label_formatter(&xfmt)
        .y_label_formatter(&yfmt)
        .draw()?;

    let (w, h) = chart.plotting_area().dim_in_pixel();
    let rgba = colorize(fill(w, h)?, (x.axis, x.range), (y.axis, y.range), color);
    // Composite onto the white background.
    let over_white = |c: u8, a: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
    let rgb = rgba.iter().flat_map(|p| [over_white(p[0], p[3]), over_white(p[1], p[3]), over_white(p[2], p[3])]).collect();
    let img = BitMapElement::with_owned_buffer((x.range.0, y.range.1), (w, h), rgb).context("raster size")?;
    chart.draw_series(std::iter::once(img))?;
    if let Some(area) = legend {
        draw_legend(&area, color, h)?;
    }
    root.present()?;
    Ok(())
}

/// A colorbar (continuous) or a list of category swatches beside the plot.
fn draw_legend<DB: DrawingBackend>(area: &DrawingArea<DB, plotters::coord::Shift>, color: &ColorBy, plot_h: u32) -> Result<()>
where
    DB::ErrorType: 'static,
{
    let text = |s: &str, pos: (i32, i32), size: u32| Text::new(s.to_string(), pos, ("sans-serif", size));
    let rgb = |c: [u8; 3]| RGBColor(c[0], c[1], c[2]);
    let top = 50;
    match color {
        ColorBy::Density => {}
        ColorBy::Continuous { axis, label, range } => {
            area.draw(&text(label, (10, top - 25), 15))?;
            let (x0, x1, bar_h) = (10, 35, plot_h as i32);
            let lut = viridis_lut();
            for i in 0..bar_h {
                let c = lut[255 - (i * 255 / (bar_h - 1).max(1)) as usize];
                area.draw(&Rectangle::new([(x0, top + i), (x1, top + i + 1)], rgb([c[0], c[1], c[2]]).filled()))?;
            }
            let fmt = formatter(*axis);
            for j in 0..=4 {
                let v = range.1 - (range.1 - range.0) * j as f64 / 4.0;
                let yy = top + (bar_h - 1) * j / 4;
                area.draw(&PathElement::new(vec![(x1, yy), (x1 + 4, yy)], BLACK))?;
                area.draw(&text(&fmt(&v), (x1 + 8, yy - 7), 13))?;
            }
        }
        ColorBy::Categorical { label, values, .. } => {
            area.draw(&text(label, (10, top - 25), 15))?;
            let row_h = 20;
            let fits = ((plot_h as i32 / row_h) as usize).max(1);
            let shown = if values.len() > fits { fits - 1 } else { values.len() };
            for (i, (v, name)) in values.iter().take(shown).enumerate() {
                let yy = top + i as i32 * row_h;
                area.draw(&Rectangle::new([(10, yy), (24, yy + 14)], rgb(color.category_color(*v)).filled()))?;
                area.draw(&text(name, (32, yy), 13))?;
            }
            if shown < values.len() {
                area.draw(&text(&format!("… {} more", values.len() - shown), (10, top + shown as i32 * row_h), 13))?;
            }
        }
    }
    Ok(())
}

/// Turn a binned grid covering the view `x` x `y` into RGBA pixels; empty
/// pixels are transparent.
pub(crate) fn colorize(mut grid: Grid, x: (Axis, (f64, f64)), y: (Axis, (f64, f64)), color: &ColorBy) -> Vec<[u8; 4]> {
    // Discrete axes put each value in a single pixel column/row; widen those
    // (display only) so they're visible: up to ±3 px, under a third of the gap.
    let spread = |(axis, r): (Axis, (f64, f64)), px: usize| match axis.is_discrete() {
        true => ((0.3 * px as f64 / (r.1 - r.0)) as usize).min(3),
        false => 0,
    };
    let (kx, ky) = (spread(x, grid.w), spread(y, grid.h));
    grid.dilate(kx, ky);
    color.rgba(&grid)
}

/// Tick labels: clock time for Time, names for Corr, integers only for discrete axes.
pub(crate) fn formatter(axis: Axis) -> Box<dyn Fn(&f64) -> String> {
    let near_int = |v: f64| (v - v.round()).abs() < 1e-6;
    match axis {
        Axis::Time => Box::new(|v| mjd_sec_to_date_time(*v).1),
        Axis::Corr => Box::new(move |v| if near_int(*v) { corr_name(v.round() as i32).into() } else { String::new() }),
        a if a.is_discrete() => Box::new(move |v| if near_int(*v) { format!("{}", v.round()) } else { String::new() }),
        _ => Box::new(|v| tick(*v)),
    }
}

/// Short tick label without floating-point noise (1.7999999999999997 -> "1.8").
fn tick(v: f64) -> String {
    let a = v.abs();
    if a != 0.0 && !(1e-3..1e7).contains(&a) {
        return format!("{v:.2e}");
    }
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

fn register_font() -> Result<()> {
    static FONT: OnceLock<Result<(), String>> = OnceLock::new();
    FONT.get_or_init(|| {
        let bytes = FONTS.iter().find_map(|p| std::fs::read(p).ok()).ok_or("no DejaVuSans.ttf font found")?;
        let bytes: &'static [u8] = Box::leak(bytes.into_boxed_slice());
        plotters::style::register_font("sans-serif", FontStyle::Normal, bytes).map_err(|_| "invalid font".to_string())
    })
    .clone()
    .map_err(|e| anyhow!(e))
}
