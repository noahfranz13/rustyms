//! Render a binned density plot with labeled axes to a PNG.

use crate::axis::Axis;
use crate::ms::{corr_name, mjd_sec_to_date_time};
use anyhow::{Context, Result, anyhow};
use plotters::prelude::*;
use plotters::style::colors::colormaps::ViridisRGB;
use std::path::Path;
use std::sync::OnceLock;

const FONTS: [&str; 2] =
    ["/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSans.ttf"];

pub struct AxisFrame {
    pub axis: Axis,
    pub label: String,
    pub range: (f64, f64),
}

/// Draw the frame, then call `fill(width, height)` for per-pixel counts of the
/// plotting area (row 0 at the top) and draw them colored by log(count).
pub fn render(
    path: &Path,
    size: (u32, u32),
    title: &str,
    x: &AxisFrame,
    y: &AxisFrame,
    fill: impl FnOnce(u32, u32) -> Result<Vec<u32>>,
) -> Result<()> {
    register_font()?;
    let root = BitMapBackend::new(path, size).into_drawing_area();
    root.fill(&WHITE)?;
    let mut chart = ChartBuilder::on(&root)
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
    let mut counts = fill(w, h)?;
    // Discrete axes put each value in a single pixel column/row; widen those
    // (display only) so they're visible: up to ±3 px, under a third of the gap.
    let spread = |a: &AxisFrame, px: u32| match a.axis.is_discrete() {
        true => ((0.3 * px as f64 / (a.range.1 - a.range.0)) as usize).min(3),
        false => 0,
    };
    dilate(&mut counts, w as usize, h as usize, spread(x, w), spread(y, h));
    let lmax = (*counts.iter().max().unwrap_or(&1) as f64).ln_1p();
    let mut rgb = Vec::with_capacity(counts.len() * 3);
    for &c in &counts {
        let col = if c == 0 { WHITE } else { ViridisRGB::get_color_normalized((c as f64).ln_1p(), 0.0, lmax) };
        rgb.extend_from_slice(&[col.0, col.1, col.2]);
    }
    let img = BitMapElement::with_owned_buffer((x.range.0, y.range.1), (w, h), rgb).context("raster size")?;
    chart.draw_series(std::iter::once(img))?;
    root.present()?;
    Ok(())
}

/// Max filter over ±kx columns and ±ky rows.
fn dilate(counts: &mut [u32], w: usize, h: usize, kx: usize, ky: usize) {
    if kx > 0 {
        for row in counts.chunks_mut(w) {
            let src = row.to_vec();
            for (i, v) in row.iter_mut().enumerate() {
                *v = src[i.saturating_sub(kx)..(i + kx + 1).min(w)].iter().copied().max().unwrap();
            }
        }
    }
    if ky > 0 {
        let src = counts.to_vec();
        for y in 0..h {
            for x in 0..w {
                counts[y * w + x] = (y.saturating_sub(ky)..(y + ky + 1).min(h)).map(|yy| src[yy * w + x]).max().unwrap();
            }
        }
    }
}

/// Tick labels: clock time for Time, names for Corr, integers only for discrete axes.
fn formatter(axis: Axis) -> Box<dyn Fn(&f64) -> String> {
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
