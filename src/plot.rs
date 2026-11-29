//! Render a binned plot with labeled axes (and a color legend) to a PNG.

use crate::axis::Axis;
use crate::color::{ColorBy, Grid, viridis_lut};
use crate::iter::Layout;
use crate::ms::{corr_name, mjd_sec_to_date_time};
use anyhow::{Context, Result, anyhow};
use plotters::coord::Shift;
use plotters::coord::types::RangedCoordf64;
use plotters::prelude::*;
use std::path::{Path, PathBuf};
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

/// One plot panel: its title and axes.
pub struct PanelSpec {
    pub title: String,
    pub x: AxisFrame,
    pub y: AxisFrame,
}

type Area<'a> = DrawingArea<BitMapBackend<'a>, Shift>;
type Chart<'a, 'b> = ChartContext<'a, BitMapBackend<'b>, Cartesian2d<RangedCoordf64, RangedCoordf64>>;

/// The plotting-area size of each of `panels` when laid out `layout.rows` x
/// `layout.cols` per page (the size to bin each panel into). Only the kind
/// of `color` matters here (whether there's a legend).
pub fn panel_dims(size: (u32, u32), page_title: Option<&str>, layout: &Layout, panels: &[PanelSpec], color: &ColorBy) -> Result<Vec<(u32, u32)>> {
    register_font()?;
    let mut scratch = vec![0u8; size.0 as usize * size.1 as usize * 3];
    let mut dims = Vec::with_capacity(panels.len());
    for page in panels.chunks(layout.per_page()) {
        let root = BitMapBackend::with_buffer(&mut scratch, size).into_drawing_area();
        let (cells, _) = split_page(&root, size, page_title, layout, color)?;
        for (slot, p) in page.iter().enumerate() {
            dims.push(build_chart(&cells[slot], p, layout, slot, page.len())?.plotting_area().dim_in_pixel());
        }
    }
    Ok(dims)
}

/// Draw `panels` laid out `layout.rows` x `layout.cols` per page, one PNG per
/// page (`plotfile`, or `<stem>_<n>.<ext>` when there are several pages),
/// with each panel's binned grid (of its `panel_dims` size, row 0 at the
/// top) colored by `color`.
#[allow(clippy::too_many_arguments)]
pub fn draw_pages(
    plotfile: &Path,
    size: (u32, u32),
    page_title: Option<&str>,
    layout: &Layout,
    panels: &[PanelSpec],
    color: &ColorBy,
    grids: Vec<Grid>,
) -> Result<Vec<PathBuf>> {
    register_font()?;
    let pages: Vec<&[PanelSpec]> = panels.chunks(layout.per_page()).collect();
    let paths = page_paths(plotfile, pages.len());
    let mut grids = grids.into_iter();
    for (page, path) in pages.iter().zip(&paths) {
        let root = BitMapBackend::new(path, size).into_drawing_area();
        root.fill(&WHITE)?;
        let (cells, legend) = split_page(&root, size, page_title, layout, color)?;
        for (slot, p) in page.iter().enumerate() {
            let mut chart = build_chart(&cells[slot], p, layout, slot, page.len())?;
            let (show_x, show_y) = layout.shows_axes(slot, page.len());
            let (xfmt, yfmt) = (formatter(p.x.axis), formatter(p.y.axis));
            // Fewer ticks in grid panels so labels (e.g. clock times) don't collide.
            let (nx, ny) = if layout.per_page() > 1 { (4, 6) } else { (10, 10) };
            let mut mesh = chart.configure_mesh();
            mesh.disable_mesh().x_label_formatter(&xfmt).y_label_formatter(&yfmt);
            if show_x { mesh.x_desc(&p.x.label).x_labels(nx) } else { mesh.x_labels(0) };
            if show_y { mesh.y_desc(&p.y.label).y_labels(ny) } else { mesh.y_labels(0) };
            mesh.draw()?;

            let (w, h) = chart.plotting_area().dim_in_pixel();
            let grid = grids.next().context("missing grid")?;
            let rgba = colorize(grid, (p.x.axis, p.x.range), (p.y.axis, p.y.range), color);
            // Composite onto the white background.
            let over_white = |c: u8, a: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
            let rgb = rgba.iter().flat_map(|q| [over_white(q[0], q[3]), over_white(q[1], q[3]), over_white(q[2], q[3])]).collect();
            let img = BitMapElement::with_owned_buffer((p.x.range.0, p.y.range.1), (w, h), rgb).context("raster size")?;
            chart.draw_series(std::iter::once(img))?;
        }
        if let Some(area) = legend {
            let h = area.dim_in_pixel().1.saturating_sub(110).max(50);
            draw_legend(&area, color, h)?;
        }
        root.present()?;
    }
    Ok(paths)
}

/// The page's panel cells (row-major) and the legend strip, if any.
fn split_page<'a>(root: &Area<'a>, size: (u32, u32), title: Option<&str>, layout: &Layout, color: &ColorBy) -> Result<(Vec<Area<'a>>, Option<Area<'a>>)> {
    let (main, legend) = match color {
        ColorBy::Density => (root.clone(), None),
        _ => {
            let (m, l) = root.split_horizontally(size.0.saturating_sub(LEGEND_WIDTH));
            (m, Some(l))
        }
    };
    let main = match title {
        Some(t) => main.titled(t, ("sans-serif", 22))?,
        None => main,
    };
    Ok((main.split_evenly((layout.rows, layout.cols)), legend))
}

/// Chart for panel `slot` of a page of `count` panels. Grids use smaller
/// text and margins; shared axes get no label area.
fn build_chart<'a, 'b>(area: &'a Area<'b>, p: &PanelSpec, layout: &Layout, slot: usize, count: usize) -> Result<Chart<'a, 'b>> {
    let grid = layout.per_page() > 1;
    let (show_x, show_y) = layout.shows_axes(slot, count);
    let chart = ChartBuilder::on(area)
        .caption(&p.title, ("sans-serif", if grid { 15 } else { 20 }))
        .margin(if grid { 8 } else { 15 })
        .x_label_area_size(match (show_x, grid) {
            (false, _) => 0,
            (true, true) => 40,
            (true, false) => 50,
        })
        .y_label_area_size(match (show_y, grid) {
            (false, _) => 0,
            (true, true) => 65,
            (true, false) => 80,
        })
        .build_cartesian_2d(p.x.range.0..p.x.range.1, p.y.range.0..p.y.range.1)?;
    Ok(chart)
}

/// `plot.png` for one page; `plot_01.png`, `plot_02.png`, ... for several.
fn page_paths(plotfile: &Path, n: usize) -> Vec<PathBuf> {
    if n <= 1 {
        return vec![plotfile.to_path_buf()];
    }
    let stem = plotfile.file_stem().map_or("plot".into(), |s| s.to_string_lossy().into_owned());
    let ext = plotfile.extension().map_or("png".into(), |e| e.to_string_lossy().into_owned());
    let width = n.to_string().len();
    (1..=n).map(|i| plotfile.with_file_name(format!("{stem}_{i:0width$}.{ext}"))).collect()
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
