//! rustyms: fast density plots of CASA Measurement Sets, with plotms-style
//! axes, data columns and data selection.
//!
//! Instead of drawing every visibility as a point, all selected samples are
//! binned into the plot's pixel grid and each pixel is colored by log(count).

pub mod axis;
pub mod datacol;
pub mod gui;
pub mod ms;
mod plot;
pub mod select;

use anyhow::{Result, bail};
use axis::{Axis, RowData, value};
use datacol::{Column, DataColumn};
use ms::MsMeta;
use rayon::prelude::*;
use rubbl_casatables::{Table, TableOpenMode};
use select::{Selection, SelectionArgs};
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

/// A validated plot request: parsed axes, data columns, selection, and an open reader.
struct Plan {
    ms: MsMeta,
    xaxis: Axis,
    yaxis: Axis,
    xdc: DataColumn,
    ydc: DataColumn,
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
        let mut dc = |axis: Axis, s: &str| -> Result<DataColumn> {
            let d = DataColumn::parse(s)?;
            if axis.uses_vis() { d.resolve(|c| ms.has_column(c), &mut warnings) } else { Ok(d) }
        };
        let (xdc, ydc) = (dc(xaxis, &req.xdatacolumn)?, dc(yaxis, &req.ydatacolumn)?);
        let sel = Selection::new(&req.selection, &ms)?;
        let reader = RowReader::new(&req.vis, &ms, [(xaxis, xdc), (yaxis, ydc)], &sel, &mut warnings)?;
        let include_flagged = xaxis.uses_flag_values() || yaxis.uses_flag_values();
        Ok(Plan { ms, xaxis, yaxis, xdc, ydc, sel, reader, include_flagged, warnings })
    }

    /// Call `f(x, y)` for every selected sample whose values are finite.
    fn for_each_xy(&mut self, progress: Option<&Progress>, mut f: impl FnMut(f64, f64)) -> Result<()> {
        let Plan { ms, xaxis, yaxis, xdc, ydc, sel, reader, include_flagged, .. } = self;
        let (xaxis, yaxis, xdc, ydc, ms) = (*xaxis, *yaxis, *xdc, *ydc, &*ms);
        for_each_sample(reader, ms, sel, *include_flagged, progress, |row, c, p| {
            let (x, y) = (value(xaxis, xdc, ms, row, c, p), value(yaxis, ydc, ms, row, c, p));
            if x.is_finite() && y.is_finite() {
                f(x, y);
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

    /// Axis labels and plot title for the given data ranges.
    fn labels(&self, xr: (f64, f64), yr: (f64, f64)) -> (String, String, String) {
        let (xl, yl) = (axis_label(self.xaxis, self.xdc, xr), axis_label(self.yaxis, self.ydc, yr));
        let short = |l: &str| l.split(" (").next().unwrap_or(l).to_string();
        let title = format!("{} vs. {}", short(&yl), short(&xl));
        (xl, yl, title)
    }
}

/// Make a PNG plot, streaming through the MS twice so memory use stays small.
pub fn plot(req: &PlotRequest) -> Result<PlotSummary> {
    let mut plan = Plan::new(req)?;

    // Pass 1: data ranges, so no sample falls outside the plot.
    let (mut xr, mut yr, mut n) = ((f64::INFINITY, f64::NEG_INFINITY), (f64::INFINITY, f64::NEG_INFINITY), 0u64);
    plan.for_each_xy(None, |x, y| {
        xr = (xr.0.min(x), xr.1.max(x));
        yr = (yr.0.min(y), yr.1.max(y));
        n += 1;
    })?;
    if n == 0 {
        bail!("the selection contains no unflagged data to plot");
    }

    let (xlabel, ylabel, title) = plan.labels(xr, yr);
    let xf = plot::AxisFrame { axis: plan.xaxis, label: xlabel, range: pad(xr, plan.xaxis) };
    let yf = plot::AxisFrame { axis: plan.yaxis, label: ylabel, range: pad(yr, plan.yaxis) };

    // Pass 2: bin into the plotting area's pixels.
    plot::render(&req.plotfile, (req.width, req.height), &title, &xf, &yf, |w, h| {
        let mut counts = vec![0u32; (w * h) as usize];
        let (sx, sy) = (w as f64 / (xf.range.1 - xf.range.0), h as f64 / (yf.range.1 - yf.range.0));
        plan.for_each_xy(None, |x, y| {
            let px = (((x - xf.range.0) * sx) as u32).min(w - 1);
            let py = (h - 1) - (((y - yf.range.0) * sy) as u32).min(h - 1);
            counts[(py * w + px) as usize] += 1;
        })?;
        Ok(counts)
    })?;

    Ok(PlotSummary { nsamples: n, xrange: xr, yrange: yr, warnings: plan.warnings })
}

/// All selected samples held in memory, for fast re-binning when zooming.
///
/// Values are stored as f32 offsets from the first sample (8 bytes per sample)
/// without losing precision on large values like TIME. Samples are sorted by
/// x, so a zoomed view only visits the samples inside its x range.
pub struct Samples {
    xy: Vec<[f32; 2]>,
    offset: (f64, f64),
    pub xrange: (f64, f64),
    pub yrange: (f64, f64),
    pub xaxis: Axis,
    pub yaxis: Axis,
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
        let mut xy = Vec::with_capacity(plan.max_samples());
        let mut offset = None;
        let (mut xr, mut yr) = ((f64::INFINITY, f64::NEG_INFINITY), (f64::INFINITY, f64::NEG_INFINITY));
        plan.for_each_xy(progress, |x, y| {
            let (ox, oy) = *offset.get_or_insert((x, y));
            xy.push([(x - ox) as f32, (y - oy) as f32]);
            xr = (xr.0.min(x), xr.1.max(x));
            yr = (yr.0.min(y), yr.1.max(y));
        })?;
        let Some(offset) = offset else { bail!("the selection contains no unflagged data to plot") };
        if let Some(p) = progress {
            p.sorting.store(true, Ordering::Relaxed);
        }
        xy.par_sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
        let (xlabel, ylabel, title) = plan.labels(xr, yr);
        Ok(Samples {
            xy,
            offset,
            xrange: xr,
            yrange: yr,
            xaxis: plan.xaxis,
            yaxis: plan.yaxis,
            xlabel,
            ylabel,
            title,
            warnings: plan.warnings,
        })
    }

    pub fn len(&self) -> usize {
        self.xy.len()
    }

    pub fn is_empty(&self) -> bool {
        self.xy.is_empty()
    }

    /// The full data ranges, padded as in the PNG plots.
    pub fn padded_ranges(&self) -> ((f64, f64), (f64, f64)) {
        (pad(self.xrange, self.xaxis), pad(self.yrange, self.yaxis))
    }

    /// Count samples per pixel of a `w` x `h` grid covering `xr` x `yr`
    /// (row 0 at the top), in parallel. Samples outside the view are skipped.
    pub fn bin(&self, xr: (f64, f64), yr: (f64, f64), w: usize, h: usize) -> Vec<u32> {
        // Only the samples inside the x range (they're sorted by x).
        let (rel0, rel1) = (xr.0 - self.offset.0, xr.1 - self.offset.0);
        let lo = self.xy.partition_point(|p| (p[0] as f64) < rel0);
        let hi = self.xy.partition_point(|p| (p[0] as f64) < rel1);
        let pts = &self.xy[lo..hi];

        // One chunk (and so one private grid) per thread: grids are megabytes,
        // so making more of them costs more than the binning itself. Grids are
        // column-major because sorted samples fill them column by column.
        let chunk = pts.len().div_ceil(rayon::current_num_threads()).max(1);
        let (sx, sy) = (w as f64 / (xr.1 - xr.0), h as f64 / (yr.1 - yr.0));
        let (ox, oy) = (self.offset.0 - xr.0, self.offset.1 - yr.0);
        let (wf, hf) = (w as f64, h as f64);
        let grids: Vec<Vec<u32>> = pts
            .par_chunks(chunk)
            .map(|c| {
                let mut grid = vec![0u32; w * h];
                for p in c {
                    let (fx, fy) = ((p[0] as f64 + ox) * sx, (p[1] as f64 + oy) * sy);
                    if fx >= 0.0 && fx < wf && fy >= 0.0 && fy < hf {
                        // SAFETY: both are finite and within [0, w) / [0, h) after the check above.
                        let (px, py) = unsafe { (fx.to_int_unchecked::<usize>(), fy.to_int_unchecked::<usize>()) };
                        grid[px * h + (h - 1 - py)] += 1;
                    }
                }
                grid
            })
            .collect();

        // Sum the per-thread grids, in parallel over blocks of pixels.
        const BLOCK: usize = 1 << 14;
        let mut total = vec![0u32; w * h];
        total.par_chunks_mut(BLOCK).enumerate().for_each(|(i, out)| {
            for g in &grids {
                out.iter_mut().zip(&g[i * BLOCK..]).for_each(|(a, b)| *a += b);
            }
        });
        // Transpose to row-major.
        let mut rows = vec![0u32; w * h];
        rows.par_chunks_mut(w.max(1)).enumerate().for_each(|(py, out)| {
            for (px, v) in out.iter_mut().enumerate() {
                *v = total[px * h + py];
            }
        });
        rows
    }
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
        axes: [(Axis, DataColumn); 2],
        sel: &Selection,
        warnings: &mut Vec<String>,
    ) -> Result<Self> {
        let uses = |a: Axis| axes.iter().any(|&(x, _)| x == a);
        let mut vis: Vec<Column> = Vec::new();
        for &(a, d) in &axes {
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
            xy,
            offset,
            xrange: (0.0, 0.0),
            yrange: (0.0, 0.0),
            xaxis: Axis::Time,
            yaxis: Axis::Amp,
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
        assert_eq!(g, vec![0, 0, 0, 2, 1, 0, 0, 0]);
    }
}
