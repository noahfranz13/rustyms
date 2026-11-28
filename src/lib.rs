//! rustyms: fast density plots of CASA Measurement Sets, with plotms-style
//! axes, data columns and data selection.
//!
//! Instead of drawing every visibility as a point, all selected samples are
//! binned into the plot's pixel grid. Each pixel is colored by log(count), or
//! by a third "color axis".

pub mod axis;
pub mod color;
pub mod datacol;
pub mod gui;
pub mod ms;
mod plot;
pub mod select;

use anyhow::{Result, bail};
use axis::{Axis, RowData, value};
use color::{ColorBy, Grid};
use datacol::{Column, DataColumn};
use ms::MsMeta;
use rayon::prelude::*;
use rubbl_casatables::{Table, TableOpenMode};
use select::{Selection, SelectionArgs};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Everything needed to make one plot, mirroring plotms parameters.
#[derive(Clone, Debug)]
pub struct PlotRequest {
    pub vis: PathBuf,
    pub xaxis: String,
    pub yaxis: String,
    pub xdatacolumn: String,
    pub ydatacolumn: String,
    /// Axis to color pixels by; "" or "none" colors by density.
    pub coloraxis: String,
    pub selection: SelectionArgs,
    pub plotfile: PathBuf,
    pub width: u32,
    pub height: u32,
}

pub struct PlotSummary {
    pub nsamples: u64,
    /// Data ranges of the plotted samples (before padding).
    pub xrange: (f64, f64),
    pub yrange: (f64, f64),
    pub color: ColorBy,
    pub warnings: Vec<String>,
}

/// Rows scanned so far and the total, for progress reporting.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicUsize,
    pub total: AtomicUsize,
    /// Set once reading is done and the samples are being sorted.
    pub sorting: AtomicBool,
}

type Range = (f64, f64);
const EMPTY: Range = (f64::INFINITY, f64::NEG_INFINITY);

fn extend(r: &mut Range, v: f64) {
    *r = (r.0.min(v), r.1.max(v));
}

/// A validated plot request: parsed axes, data columns, selection, and an open reader.
struct Plan {
    ms: MsMeta,
    xaxis: Axis,
    yaxis: Axis,
    caxis: Option<Axis>,
    xdc: DataColumn,
    ydc: DataColumn,
    /// A visibility color axis uses the y data column.
    cdc: DataColumn,
    sel: Selection,
    reader: RowReader,
    include_flagged: bool,
    warnings: Vec<String>,
}

impl Plan {
    fn new(req: &PlotRequest) -> Result<Self> {
        let ms = MsMeta::load(&req.vis)?;
        let mut warnings = Vec::new();
        let (xaxis, yaxis) = (Axis::parse(&req.xaxis)?, Axis::parse(&req.yaxis)?);
        let caxis = match req.coloraxis.trim().to_lowercase().as_str() {
            "" | "none" => None,
            s => Some(Axis::parse(s)?),
        };
        let mut dc = |axis: Axis, s: &str| -> Result<DataColumn> {
            let d = DataColumn::parse(s)?;
            if axis.uses_vis() { d.resolve(|c| ms.has_column(c), &mut warnings) } else { Ok(d) }
        };
        let (xdc, ydc) = (dc(xaxis, &req.xdatacolumn)?, dc(yaxis, &req.ydatacolumn)?);
        let cdc = match caxis {
            Some(a) => dc(a, &req.ydatacolumn)?,
            None => ydc,
        };
        warnings.dedup();
        let sel = Selection::new(&req.selection, &ms)?;
        let mut axes = vec![(xaxis, xdc), (yaxis, ydc)];
        axes.extend(caxis.map(|a| (a, cdc)));
        let reader = RowReader::new(&req.vis, &ms, &axes, &sel, &mut warnings)?;
        let include_flagged = axes.iter().any(|(a, _)| a.uses_flag_values());
        Ok(Plan { ms, xaxis, yaxis, caxis, xdc, ydc, cdc, sel, reader, include_flagged, warnings })
    }

    /// Call `f(x, y, c)` for every selected sample whose values are finite.
    /// `c` is the color-axis value (0 without a color axis).
    fn for_each_xyc(&mut self, progress: Option<&Progress>, mut f: impl FnMut(f64, f64, f64)) -> Result<()> {
        let Plan { ms, xaxis, yaxis, caxis, xdc, ydc, cdc, sel, reader, include_flagged, .. } = self;
        let (xaxis, yaxis, caxis, xdc, ydc, cdc, ms) = (*xaxis, *yaxis, *caxis, *xdc, *ydc, *cdc, &*ms);
        for_each_sample(reader, ms, sel, *include_flagged, progress, |row, ch, p| {
            let (x, y) = (value(xaxis, xdc, ms, row, ch, p), value(yaxis, ydc, ms, row, ch, p));
            let c = caxis.map_or(0.0, |a| value(a, cdc, ms, row, ch, p));
            if x.is_finite() && y.is_finite() && c.is_finite() {
                f(x, y, c);
            }
        })
    }

    /// Upper bound on the number of samples, from the row-level selection.
    fn max_samples(&self) -> usize {
        (0..self.ms.nrow)
            .filter(|&r| self.sel.row_selected(&self.ms, r))
            .map(|r| {
                let dd = self.ms.ddid[r] as usize;
                self.sel.chans[dd].len() * self.sel.corrs[dd].len()
            })
            .sum()
    }

    /// How to color pixels, given the range of color-axis values.
    fn color_by(&self, crange: Range) -> ColorBy {
        match self.caxis {
            None => ColorBy::Density,
            Some(axis) => {
                let label = axis_label(axis, self.cdc, crange);
                if axis.is_categorical() {
                    ColorBy::Categorical { axis, label, values: self.categories(axis) }
                } else {
                    ColorBy::Continuous { axis, label, range: crange }
                }
            }
        }
    }

    /// Values of a categorical axis in the row selection, with legend labels.
    fn categories(&self, axis: Axis) -> Vec<(i64, String)> {
        let ms = &self.ms;
        let rows: Vec<usize> = (0..ms.nrow).filter(|&r| self.sel.row_selected(ms, r)).collect();
        let named = |id: i64, names: &[String]| match names.get(id as usize) {
            Some(n) if !n.is_empty() => format!("{id}: {n}"),
            _ => id.to_string(),
        };
        let mut out = BTreeMap::new();
        let mut from_column = |col: &[i32], names: &[String]| {
            for &r in &rows {
                out.entry(col[r] as i64).or_insert_with(|| named(col[r] as i64, names));
            }
        };
        match axis {
            Axis::Scan => from_column(&ms.scan, &[]),
            Axis::Field => from_column(&ms.field, &ms.field_names),
            Axis::Ant1 => from_column(&ms.ant1, &ms.ant_names),
            Axis::Ant2 => from_column(&ms.ant2, &ms.ant_names),
            Axis::Observation => from_column(&ms.obs, &[]),
            Axis::Intent => from_column(&ms.state, &ms.state_modes),
            Axis::Feed1 => from_column(&ms.feed1, &[]),
            Axis::Feed2 => from_column(&ms.feed2, &[]),
            Axis::Spw => {
                for &r in &rows {
                    let w = ms.spw_of_row(r) as i64;
                    out.entry(w).or_insert_with(|| named(w, &ms.spw_names));
                }
            }
            Axis::Corr => {
                for &r in &rows {
                    let types = &ms.pol_corr_types[ms.pol_of_row(r)];
                    for &i in &self.sel.corrs[ms.ddid[r] as usize] {
                        out.entry(types[i] as i64).or_insert_with(|| ms::corr_name(types[i]).to_string());
                    }
                }
            }
            Axis::Flag | Axis::FlagRow => {
                out.insert(0, "unflagged".into());
                out.insert(1, "flagged".into());
            }
            _ => {}
        }
        out.into_iter().collect()
    }

    /// Axis labels and plot title for the given data ranges.
    fn labels(&self, xr: Range, yr: Range, color: &ColorBy) -> (String, String, String) {
        let (xl, yl) = (axis_label(self.xaxis, self.xdc, xr), axis_label(self.yaxis, self.ydc, yr));
        let short = |l: &str| l.split(" (").next().unwrap_or(l).to_string();
        let mut title = format!("{} vs. {}", short(&yl), short(&xl));
        if let ColorBy::Continuous { label, .. } | ColorBy::Categorical { label, .. } = color {
            title += &format!(", colored by {}", short(label));
        }
        (xl, yl, title)
    }
}

/// Make a PNG plot, streaming through the MS twice so memory use stays small.
pub fn plot(req: &PlotRequest) -> Result<PlotSummary> {
    let mut plan = Plan::new(req)?;

    // Pass 1: data ranges, so no sample falls outside the plot.
    let (mut xr, mut yr, mut cr, mut n) = (EMPTY, EMPTY, EMPTY, 0u64);
    plan.for_each_xyc(None, |x, y, c| {
        extend(&mut xr, x);
        extend(&mut yr, y);
        extend(&mut cr, c);
        n += 1;
    })?;
    if n == 0 {
        bail!("the selection contains no unflagged data to plot");
    }

    let color = plan.color_by(cr);
    let (xlabel, ylabel, title) = plan.labels(xr, yr, &color);
    let xf = plot::AxisFrame { axis: plan.xaxis, label: xlabel, range: pad(xr, plan.xaxis) };
    let yf = plot::AxisFrame { axis: plan.yaxis, label: ylabel, range: pad(yr, plan.yaxis) };

    // Pass 2: bin into the plotting area's pixels.
    plot::render(&req.plotfile, (req.width, req.height), &title, &xf, &yf, &color, |w, h| {
        let mut grid = Grid::new(w as usize, h as usize, color.channels());
        let (sx, sy) = (w as f64 / (xf.range.1 - xf.range.0), h as f64 / (yf.range.1 - yf.range.0));
        plan.for_each_xyc(None, |x, y, c| {
            let px = (((x - xf.range.0) * sx) as u32).min(w - 1);
            let py = (h - 1) - (((y - yf.range.0) * sy) as u32).min(h - 1);
            grid.add((py * w + px) as usize, c, &color);
        })?;
        Ok(grid)
    })?;

    Ok(PlotSummary { nsamples: n, xrange: xr, yrange: yr, color, warnings: plan.warnings })
}

/// Sample values as f32 offsets: (x, y), or (x, y, color) with a color axis.
enum Points {
    Xy(Vec<[f32; 2]>),
    Xyc(Vec<[f32; 3]>),
}

/// All selected samples held in memory, for fast re-binning when zooming.
///
/// Values are stored as f32 offsets from the first sample (8 bytes per sample,
/// 12 with a color axis) without losing precision on large values like TIME.
/// Samples are sorted by x, so a zoomed view only visits the samples inside
/// its x range.
pub struct Samples {
    points: Points,
    offset: (f64, f64, f64),
    pub xrange: Range,
    pub yrange: Range,
    pub xaxis: Axis,
    pub yaxis: Axis,
    pub color: ColorBy,
    pub xlabel: String,
    pub ylabel: String,
    pub title: String,
    pub warnings: Vec<String>,
}

impl Samples {
    pub fn load(req: &PlotRequest, progress: Option<&Progress>) -> Result<Self> {
        let mut plan = Plan::new(req)?;
        if let Some(p) = progress {
            p.total.store(plan.ms.nrow, Ordering::Relaxed);
        }
        let cap = plan.max_samples();
        let mut points = match plan.caxis {
            None => Points::Xy(Vec::with_capacity(cap)),
            Some(_) => Points::Xyc(Vec::with_capacity(cap)),
        };
        // For a categorical color axis, store each sample's palette slot
        // instead of its value, so binning needs no per-sample arithmetic.
        let first_category = plan.caxis.filter(|a| a.is_categorical()).map(|a| plan.categories(a).first().map_or(0, |c| c.0));
        let mut offset = None;
        let (mut xr, mut yr, mut cr) = (EMPTY, EMPTY, EMPTY);
        plan.for_each_xyc(progress, |x, y, c| {
            let (ox, oy, oc) = *offset.get_or_insert((x, y, c));
            match &mut points {
                Points::Xy(v) => v.push([(x - ox) as f32, (y - oy) as f32]),
                Points::Xyc(v) => {
                    let cv = match first_category {
                        Some(min) => color::palette_slot(c.round() as i64, min) as f32,
                        None => (c - oc) as f32,
                    };
                    v.push([(x - ox) as f32, (y - oy) as f32, cv]);
                }
            }
            extend(&mut xr, x);
            extend(&mut yr, y);
            extend(&mut cr, c);
        })?;
        let Some(offset) = offset else { bail!("the selection contains no unflagged data to plot") };
        if let Some(p) = progress {
            p.sorting.store(true, Ordering::Relaxed);
        }
        match &mut points {
            Points::Xy(v) => v.par_sort_unstable_by(|a, b| a[0].total_cmp(&b[0])),
            Points::Xyc(v) => v.par_sort_unstable_by(|a, b| a[0].total_cmp(&b[0])),
        }
        let color = plan.color_by(cr);
        let (xlabel, ylabel, title) = plan.labels(xr, yr, &color);
        Ok(Samples {
            points,
            offset,
            xrange: xr,
            yrange: yr,
            xaxis: plan.xaxis,
            yaxis: plan.yaxis,
            color,
            xlabel,
            ylabel,
            title,
            warnings: plan.warnings,
        })
    }

    pub fn len(&self) -> usize {
        match &self.points {
            Points::Xy(v) => v.len(),
            Points::Xyc(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The full data ranges, padded as in the PNG plots.
    pub fn padded_ranges(&self) -> (Range, Range) {
        (pad(self.xrange, self.xaxis), pad(self.yrange, self.yaxis))
    }

    /// Bin the samples into a `w` x `h` grid covering `xr` x `yr` (row 0 at
    /// the top), in parallel. Samples outside the view are skipped.
    pub fn bin(&self, xr: Range, yr: Range, w: usize, h: usize) -> Grid {
        match &self.points {
            Points::Xy(p) => self.bin_points(p, xr, yr, w, h),
            Points::Xyc(p) => self.bin_points(p, xr, yr, w, h),
        }
    }

    fn bin_points<const N: usize>(&self, all: &[[f32; N]], xr: Range, yr: Range, w: usize, h: usize) -> Grid {
        // Only the samples inside the x range (they're sorted by x).
        let (rel0, rel1) = (xr.0 - self.offset.0, xr.1 - self.offset.0);
        let lo = all.partition_point(|p| (p[0] as f64) < rel0);
        let hi = all.partition_point(|p| (p[0] as f64) < rel1);
        let pts = &all[lo..hi];
        let k = self.color.channels();
        // The coloring mode is chosen once here, so each inner loop is specialized.
        match &self.color {
            ColorBy::Density => accumulate(pts, self.offset, xr, yr, w, h, k, |g, i, _| g.counts[i] += 1),
            ColorBy::Continuous { range, .. } => {
                // t = (value - range.0) / span, with value = p[2] + offset.
                let base = range.0 - self.offset.2;
                let inv = if range.1 > range.0 { 1.0 / (range.1 - range.0) } else { 0.0 };
                accumulate(pts, self.offset, xr, yr, w, h, k, |g, i, p| {
                    g.counts[i] += 1;
                    g.sums[i] += ((p[N - 1] as f64 - base) * inv).clamp(0.0, 1.0) as f32;
                })
            }
            ColorBy::Categorical { .. } => {
                let pal = color::PALETTE.map(|c| c.map(|v| v as f32));
                accumulate(pts, self.offset, xr, yr, w, h, k, |g, i, p| {
                    g.counts[i] += 1;
                    let c = pal[p[N - 1] as usize % pal.len()];
                    let s = &mut g.sums[i * 3..i * 3 + 3];
                    s[0] += c[0];
                    s[1] += c[1];
                    s[2] += c[2];
                })
            }
        }
    }
}

/// Bin `pts` into a `w` x `h` grid over `xr` x `yr` (row 0 at the top),
/// calling `add(grid, pixel, point)` for each point in view.
///
/// One chunk (and so one private grid) per thread: grids are megabytes, so
/// making more of them costs more than the binning itself. Grids are
/// column-major because x-sorted samples fill them column by column.
#[allow(clippy::too_many_arguments)]
fn accumulate<const N: usize>(
    pts: &[[f32; N]],
    offset: (f64, f64, f64),
    xr: Range,
    yr: Range,
    w: usize,
    h: usize,
    k: usize,
    add: impl Fn(&mut Grid, usize, &[f32; N]) + Sync,
) -> Grid {
    let chunk = pts.len().div_ceil(rayon::current_num_threads()).max(1);
    let (sx, sy) = (w as f64 / (xr.1 - xr.0), h as f64 / (yr.1 - yr.0));
    let (ox, oy) = (offset.0 - xr.0, offset.1 - yr.0);
    let (wf, hf) = (w as f64, h as f64);
    let grids: Vec<Grid> = pts
        .par_chunks(chunk)
        .map(|c| {
            let mut grid = Grid::new(w, h, k);
            for p in c {
                let (fx, fy) = ((p[0] as f64 + ox) * sx, (p[1] as f64 + oy) * sy);
                if fx >= 0.0 && fx < wf && fy >= 0.0 && fy < hf {
                    // SAFETY: both are finite and within [0, w) / [0, h) after the check above.
                    let (px, py) = unsafe { (fx.to_int_unchecked::<usize>(), fy.to_int_unchecked::<usize>()) };
                    add(&mut grid, px * h + (h - 1 - py), p);
                }
            }
            grid
        })
        .collect();
    Grid::sum(&grids, w, h, k).from_col_major()
}

fn axis_label(axis: Axis, dc: DataColumn, range: (f64, f64)) -> String {
    match axis {
        Axis::Time => format!("Time (UTC, {})", ms::mjd_sec_to_date_time(range.0).0),
        _ => axis.label(dc),
    }
}

/// Widen a data range a little so edge samples aren't drawn on the frame.
fn pad((lo, hi): (f64, f64), axis: Axis) -> (f64, f64) {
    let p = if axis.is_discrete() {
        0.5
    } else if hi > lo {
        0.02 * (hi - lo)
    } else {
        (lo.abs() * 0.01).max(1e-9) // constant values: any small window
    };
    (lo - p, hi + p)
}

/// Reads the per-row cells the plot needs.
struct RowReader {
    table: Table,
    vis: Vec<Column>,
    weight: bool,
    sigma: bool,
    wtsp: bool,
    sigmasp: bool,
    uvw: bool,
}

impl RowReader {
    fn new(
        path: &std::path::Path,
        ms: &MsMeta,
        axes: &[(Axis, DataColumn)],
        sel: &Selection,
        warnings: &mut Vec<String>,
    ) -> Result<Self> {
        let uses = |a: Axis| axes.iter().any(|&(x, _)| x == a);
        let mut vis: Vec<Column> = Vec::new();
        for &(a, d) in axes {
            for c in d.columns() {
                if a.uses_vis() && !vis.contains(&c) {
                    vis.push(c);
                }
            }
        }
        let has_wtsp = ms.has_column("WEIGHT_SPECTRUM");
        let has_sigmasp = ms.has_column("SIGMA_SPECTRUM");
        if uses(Axis::WtSp) && !has_wtsp {
            warnings.push("WEIGHT_SPECTRUM does not exist; plotting WEIGHT instead".into());
        }
        if uses(Axis::SigmaSp) && !has_sigmasp {
            warnings.push("SIGMA_SPECTRUM does not exist; plotting SIGMA instead".into());
        }
        Ok(RowReader {
            table: Table::open(path, TableOpenMode::Read)?,
            vis,
            weight: uses(Axis::Wt) || uses(Axis::WtAmp) || (uses(Axis::WtSp) && !has_wtsp),
            sigma: uses(Axis::Sigma) || (uses(Axis::SigmaSp) && !has_sigmasp),
            wtsp: uses(Axis::WtSp) && has_wtsp,
            sigmasp: uses(Axis::SigmaSp) && has_sigmasp,
            uvw: axes.iter().any(|&(a, _)| a.uses_uvw()) || sel.needs_uvw(),
        })
    }

    fn read(&mut self, r: usize, row: &mut RowData) -> Result<()> {
        let t = &mut self.table;
        let r64 = r as u64;
        for &c in &self.vis {
            row.vis[c as usize] = t.get_cell_as_vec(c.ms_name(), r64)?;
        }
        row.flag = t.get_cell_as_vec("FLAG", r64)?;
        if self.weight {
            row.weight = t.get_cell_as_vec("WEIGHT", r64)?;
        }
        if self.sigma {
            row.sigma = t.get_cell_as_vec("SIGMA", r64)?;
        }
        if self.wtsp {
            row.wtsp = t.get_cell_as_vec("WEIGHT_SPECTRUM", r64)?;
        }
        if self.sigmasp {
            row.sigmasp = t.get_cell_as_vec("SIGMA_SPECTRUM", r64)?;
        }
        if self.uvw {
            let uvw: Vec<f64> = t.get_cell_as_vec("UVW", r64)?;
            row.uvw = [uvw[0], uvw[1], uvw[2]];
        }
        Ok(())
    }
}

/// Call `f(row, chan, corr)` for every selected (and, unless `include_flagged`,
/// unflagged) sample.
fn for_each_sample(
    reader: &mut RowReader,
    ms: &MsMeta,
    sel: &Selection,
    include_flagged: bool,
    progress: Option<&Progress>,
    mut f: impl FnMut(&RowData, usize, usize),
) -> Result<()> {
    let mut row = RowData::default();
    for r in 0..ms.nrow {
        if let Some(p) = progress
            && r.is_multiple_of(1024)
        {
            p.done.store(r, Ordering::Relaxed);
        }
        if !sel.row_selected(ms, r) || (!include_flagged && ms.flag_row[r]) {
            continue;
        }
        reader.read(r, &mut row)?;
        if !sel.uv_selected(ms, r, &row.uvw) {
            continue;
        }
        let dd = ms.ddid[r] as usize;
        row.r = r;
        row.spw = ms.spw_of_row(r);
        row.ncorr = ms.pol_corr_types[ms.pol_of_row(r)].len();
        for &c in &sel.chans[dd] {
            for &p in &sel.corrs[dd] {
                if include_flagged || !row.flag[c * row.ncorr + p] {
                    f(&row, c, p);
                }
            }
        }
    }
    if let Some(p) = progress {
        p.done.store(ms.nrow, Ordering::Relaxed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(points: &[(f64, f64)]) -> Samples {
        let offset = points[0];
        let mut xy: Vec<[f32; 2]> = points.iter().map(|&(x, y)| [(x - offset.0) as f32, (y - offset.1) as f32]).collect();
        xy.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
        Samples {
            points: Points::Xy(xy),
            offset: (offset.0, offset.1, 0.0),
            xrange: (0.0, 0.0),
            yrange: (0.0, 0.0),
            xaxis: Axis::Time,
            yaxis: Axis::Amp,
            color: ColorBy::Density,
            xlabel: String::new(),
            ylabel: String::new(),
            title: String::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn bin_places_points_and_skips_outside() {
        // Large x values like MJD seconds, stored as offsets.
        let t0 = 5.27e9;
        let s = samples(&[(t0 + 0.5, 0.5), (t0 + 3.5, 1.5), (t0 + 3.5, 1.5), (t0 + 9.0, 0.5), (t0 - 1.0, 0.5)]);
        // 4 x 2 pixels over x in [t0, t0+4), y in [0, 2).
        let g = s.bin((t0, t0 + 4.0), (0.0, 2.0), 4, 2);
        // Row 0 is the top (y in [1, 2)), row 1 the bottom (y in [0, 1)).
        assert_eq!(g.counts, vec![0, 0, 0, 2, 1, 0, 0, 0]);
    }

    /// The fast in-memory binning (palette slots, offsets) must color pixels
    /// exactly like the streaming PNG path (`Grid::add` on raw values).
    #[test]
    fn in_memory_color_matches_streaming() {
        // (x, y, color value) for corr types RR=5, LL=8 and a continuous value.
        let pts = [(0.5, 0.5, 5.0), (0.6, 0.5, 8.0), (1.5, 0.5, 8.0), (1.5, 1.5, 5.0)];
        let cases = [
            ColorBy::Categorical { axis: Axis::Corr, label: String::new(), values: vec![(5, "RR".into()), (8, "LL".into())] },
            ColorBy::Continuous { axis: Axis::Amp, label: String::new(), range: (5.0, 8.0) },
        ];
        for color in cases {
            let mut stream = Grid::new(2, 2, color.channels());
            for &(x, y, c) in &pts {
                stream.add((1 - y as usize) * 2 + x as usize, c, &color);
            }
            let offset = (pts[0].0, pts[0].1, pts[0].2);
            let mut xyc: Vec<[f32; 3]> = pts
                .iter()
                .map(|&(x, y, c)| {
                    let cv = match &color {
                        ColorBy::Categorical { values, .. } => color::palette_slot(c as i64, values[0].0) as f32,
                        _ => (c - offset.2) as f32,
                    };
                    [(x - offset.0) as f32, (y - offset.1) as f32, cv]
                })
                .collect();
            xyc.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
            let mut s = samples(&[(0.0, 0.0)]);
            s.points = Points::Xyc(xyc);
            s.offset = offset;
            s.color = color.clone();
            let mem = s.bin((0.0, 2.0), (0.0, 2.0), 2, 2);
            assert_eq!(mem.counts, stream.counts);
            assert_eq!(color.rgba(&mem), color.rgba(&stream));
        }
    }
}
