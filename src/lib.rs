//! rustyms: fast density plots of CASA Measurement Sets, with plotms-style
//! axes, data columns and data selection.
//!
//! Instead of drawing every visibility as a point, all selected samples are
//! binned into the plot's pixel grid and each pixel is colored by log(count).

pub mod axis;
pub mod datacol;
pub mod ms;
mod plot;
pub mod select;

use anyhow::{Result, bail};
use axis::{Axis, RowData, value};
use datacol::{Column, DataColumn};
use ms::MsMeta;
use rubbl_casatables::{Table, TableOpenMode};
use select::{Selection, SelectionArgs};
use std::path::PathBuf;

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

pub fn plot(req: &PlotRequest) -> Result<PlotSummary> {
    let ms = MsMeta::load(&req.vis)?;
    let mut warnings = Vec::new();

    let (xaxis, yaxis) = (Axis::parse(&req.xaxis)?, Axis::parse(&req.yaxis)?);
    let mut dc = |axis: Axis, s: &str| -> Result<DataColumn> {
        let d = DataColumn::parse(s)?;
        if axis.uses_vis() { d.resolve(|c| ms.has_column(c), &mut warnings) } else { Ok(d) }
    };
    let (xdc, ydc) = (dc(xaxis, &req.xdatacolumn)?, dc(yaxis, &req.ydatacolumn)?);
    let sel = Selection::new(&req.selection, &ms)?;
    let mut reader = RowReader::new(&req.vis, &ms, [(xaxis, xdc), (yaxis, ydc)], &sel, &mut warnings)?;
    let include_flagged = xaxis.uses_flag_values() || yaxis.uses_flag_values();

    // Pass 1: data ranges, so no sample falls outside the plot.
    let (mut xr, mut yr, mut n) = ((f64::INFINITY, f64::NEG_INFINITY), (f64::INFINITY, f64::NEG_INFINITY), 0u64);
    for_each_sample(&mut reader, &ms, &sel, include_flagged, |row, c, p| {
        let (x, y) = (value(xaxis, xdc, &ms, row, c, p), value(yaxis, ydc, &ms, row, c, p));
        if x.is_finite() && y.is_finite() {
            xr = (xr.0.min(x), xr.1.max(x));
            yr = (yr.0.min(y), yr.1.max(y));
            n += 1;
        }
    })?;
    if n == 0 {
        bail!("the selection contains no unflagged data to plot");
    }

    let xf = plot::AxisFrame { axis: xaxis, label: axis_label(xaxis, xdc, xr), range: pad(xr, xaxis) };
    let yf = plot::AxisFrame { axis: yaxis, label: axis_label(yaxis, ydc, yr), range: pad(yr, yaxis) };
    let short = |l: &str| l.split(" (").next().unwrap_or(l).to_string();
    let title = format!("{} vs. {}", short(&yf.label), short(&xf.label));

    // Pass 2: bin into the plotting area's pixels.
    plot::render(&req.plotfile, (req.width, req.height), &title, &xf, &yf, |w, h| {
        let mut counts = vec![0u32; (w * h) as usize];
        let (sx, sy) = (w as f64 / (xf.range.1 - xf.range.0), h as f64 / (yf.range.1 - yf.range.0));
        for_each_sample(&mut reader, &ms, &sel, include_flagged, |row, c, p| {
            let (x, y) = (value(xaxis, xdc, &ms, row, c, p), value(yaxis, ydc, &ms, row, c, p));
            if x.is_finite() && y.is_finite() {
                let px = (((x - xf.range.0) * sx) as u32).min(w - 1);
                let py = (h - 1) - (((y - yf.range.0) * sy) as u32).min(h - 1);
                counts[(py * w + px) as usize] += 1;
            }
        })?;
        Ok(counts)
    })?;

    Ok(PlotSummary { nsamples: n, xrange: xr, yrange: yr, warnings })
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
    mut f: impl FnMut(&RowData, usize, usize),
) -> Result<()> {
    let mut row = RowData::default();
    for r in 0..ms.nrow {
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
    Ok(())
}
