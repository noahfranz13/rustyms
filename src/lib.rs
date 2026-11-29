//! rustyms: fast density plots of CASA Measurement Sets, with plotms-style
//! axes, data columns and data selection.
//!
//! Instead of drawing every visibility as a point, all selected samples are
//! binned into the plot's pixel grid. Each pixel is colored by log(count), or
//! by a third "color axis".

pub mod average;
pub mod axis;
pub mod blockread;
pub mod color;
pub mod datacol;
mod grow;
pub mod gui;
pub mod iter;
pub mod ms;
mod plot;
mod reader;
pub mod select;

/// Keep the raw data of the last plot's selection in memory when it fits, so
/// the next plot of the same rows doesn't read the disk (the GUI turns it on).
pub fn enable_row_cache() {
    reader::enable_row_cache();
}

/// Bytes held by the row cache (0 when there's none).
pub fn row_cache_bytes() -> usize {
    reader::row_cache_bytes()
}

use anyhow::{Context, Result, bail};
use average::{AvgArgs, Averaging};
use axis::{Axis, RowData, value};
use reader::RowReader;
use color::{ColorBy, Grid};
use datacol::DataColumn;
use grow::GrowGrid;
use iter::{IterArgs, IterAxis, Layout};
use ms::MsMeta;
use rayon::prelude::*;
use select::{Selection, SelectionArgs};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Everything needed to make one plot, mirroring plotms parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct PlotRequest {
    pub vis: PathBuf,
    pub xaxis: String,
    pub yaxis: String,
    pub xdatacolumn: String,
    pub ydatacolumn: String,
    /// Axis to color pixels by; "" or "none" colors by density.
    pub coloraxis: String,
    pub selection: SelectionArgs,
    pub averaging: AvgArgs,
    pub iteration: IterArgs,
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
    /// Number of plot panels (iteration values) and the PNG files written.
    pub npanels: usize,
    pub files: Vec<PathBuf>,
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

/// Which group a sample is in, so a loaded plot can be narrowed to some
/// groups without reading again: its spectral window and correlation type,
/// packed as `spw * 64 + correlation type`. Where samples are grouped only by
/// correlation (binned panels, or averaging across spws), spw is 0.
type Facet = usize;

fn facet(spw: usize, corr: i32) -> Facet {
    spw * 64 + (corr as usize & 63)
}

fn facet_corr(f: Facet) -> Facet {
    f & 63
}

fn extend(r: &mut Range, v: f64) {
    *r = (r.0.min(v), r.1.max(v));
}

/// Maps iteration keys to panel indices, caching the last lookup because
/// consecutive samples usually belong to the same panel.
#[derive(Default)]
struct PanelIndex {
    map: HashMap<i64, usize>,
    keys: Vec<i64>,
    last: Option<(i64, usize)>,
}

impl PanelIndex {
    /// The panel for `key`, adding it if new (then the bool is true).
    fn index(&mut self, key: i64) -> (usize, bool) {
        if let Some((k, i)) = self.last
            && k == key
        {
            return (i, false);
        }
        let n = self.keys.len();
        let i = *self.map.entry(key).or_insert(n);
        if i == n {
            self.keys.push(key);
        }
        self.last = Some((key, i));
        (i, i == n)
    }
}

/// A validated plot request: parsed axes, data columns, selection, and an open reader.
struct Plan {
    ms: Arc<MsMeta>,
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
    avg: Option<Averaging>,
    iter: Option<IterAxis>,
    layout: Layout,
    warnings: Vec<String>,
    /// Rows whose value of a row-level axis is outside its range are skipped.
    windows: Vec<(Axis, Range)>,
}

impl Plan {
    fn new(req: &PlotRequest) -> Result<Self> {
        let ms = MsMeta::load_cached(&req.vis)?;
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

        let avg = Averaging::parse(&req.averaging)?;
        if let Some(a) = &avg {
            axes.iter().try_for_each(|&(axis, _)| a.check_axis(axis))?;
        }
        let iter = IterAxis::parse(&req.iteration.iteraxis)?;
        if iter == Some(IterAxis::Spw) && avg.is_some_and(|a| a.spw) {
            bail!("can't iterate over spw while averaging over spw");
        }
        let layout = Layout::new(&req.iteration, iter.is_some(), &mut warnings);

        let reader = RowReader::new(&req.vis, &ms, &axes, &sel, avg.as_ref(), &mut warnings)?;
        let include_flagged = axes.iter().any(|(a, _)| a.uses_flag_values());
        Ok(Plan { ms, xaxis, yaxis, caxis, xdc, ydc, cdc, sel, reader, include_flagged, avg, iter, layout, warnings, windows: Vec::new() })
    }

    /// Fold every plotted sample (averaged, if averaging is on) whose values
    /// are finite into per-thread states from `init`, with `f(state, x, y,
    /// c, key, facet)`, and return the states. `c` is the color-axis value (0
    /// without a color axis), `key` the iteration value (0 without
    /// iteration) and `facet` the sample's spw and correlation (see `Facet`). With antenna iteration a baseline's samples are passed
    /// once for each of its two antennas. `stop` can end the pass early,
    /// with a `Cancelled` error.
    fn fold_points<A: Send>(
        &mut self,
        progress: Option<&Progress>,
        stop: Option<&(dyn Fn() -> bool + Sync)>,
        init: impl Fn() -> A + Sync,
        f: impl Fn(&mut A, f64, f64, f64, i64, Facet) + Sync,
    ) -> Result<Vec<A>> {
        let Plan { ms, xaxis, yaxis, caxis, xdc, ydc, cdc, sel, reader, include_flagged, avg, iter, windows, .. } = self;
        let (xaxis, yaxis, caxis, xdc, ydc, cdc, ms, sel, iter, include_flagged) =
            (*xaxis, *yaxis, *caxis, *xdc, *ydc, *cdc, &*ms, &*sel, *iter, *include_flagged);
        let nant = ms.nant();
        let emit = |a: &mut A, x: f64, y: f64, c: f64, keys: (i64, Option<i64>), facet: Facet| {
            if x.is_finite() && y.is_finite() && c.is_finite() {
                f(a, x, y, c, keys.0, facet);
                if let Some(k) = keys.1 {
                    f(a, x, y, c, k, facet);
                }
            }
        };
        let in_windows = |r: usize| {
            windows.iter().all(|&(axis, (lo, hi))| axis.row_value(ms, r).is_none_or(|v| v >= lo && v <= hi))
        };
        let want = |r: usize| sel.row_selected(ms, r) && (include_flagged || !ms.flag_row[r]) && in_windows(r);
        match avg {
            None => {
                let states = reader::par_blocks(
                    reader,
                    ms,
                    &want,
                    progress,
                    stop,
                    false,
                    || (init(), RowData::default()),
                    |(a, row), _, _, block| {
                        for r in block.rows() {
                            block.copy_row(r, row);
                            if !sel.uv_selected(ms, r, &row.uvw) {
                                continue;
                            }
                            let dd = ms.ddid[r] as usize;
                            let types = &ms.pol_corr_types[ms.pol_of_row(r)];
                            row.spw = ms.spw_of_row(r);
                            row.ncorr = types.len();
                            for &ch in &sel.chans[dd] {
                                for &p in &sel.corrs[dd] {
                                    if !include_flagged && row.flag[ch * row.ncorr + p] {
                                        continue;
                                    }
                                    let (x, y) = (value(xaxis, xdc, ms, row, ch, p), value(yaxis, ydc, ms, row, ch, p));
                                    let c = caxis.map_or(0.0, |ax| value(ax, cdc, ms, row, ch, p));
                                    let keys = iter.map_or((0, None), |it| {
                                        it.keys(nant, ms.scan[r], ms.field[r], row.spw, ms.ant1[r], ms.ant2[r], ms.time[r], types[p])
                                    });
                                    emit(a, x, y, c, keys, facet(row.spw, types[p]));
                                }
                            }
                        }
                    },
                )?;
                Ok(states.into_iter().map(|(a, _)| a).collect())
            }
            Some(avg) => {
                let mut axes = vec![(xaxis, xdc), (yaxis, ydc)];
                axes.extend(caxis.map(|a| (a, cdc)));
                average::fold_averaged(reader, ms, sel, include_flagged, progress, stop, avg, &axes, init, |a, pt| {
                    let (x, y) = (pt.value(0, xaxis, xdc), pt.value(1, yaxis, ydc));
                    let c = caxis.map_or(0.0, |ax| pt.value(2, ax, cdc));
                    let r = pt.row();
                    let keys = iter.map_or((0, None), |it| {
                        it.keys(nant, ms.scan[r], ms.field[r], pt.spw(), ms.ant1[r], ms.ant2[r], pt.time(), pt.corr_type)
                    });
                    // Averaged across spws, a sample has no single spw.
                    emit(a, x, y, c, keys, facet(if avg.spw { 0 } else { pt.spw() }, pt.corr_type));
                })
            }
        }
    }

    /// A range sure to hold every plotted value of `axis`, from the
    /// metadata alone (for row-level axes, channels, frequencies,
    /// correlations, phase and flags); None for axes known only from the data.
    fn known_range(&self, axis: Axis) -> Option<Range> {
        use Axis::*;
        let (ms, sel) = (&self.ms, &self.sel);
        let rows = || (0..ms.nrow).filter(|&r| sel.row_selected(ms, r) && (self.include_flagged || !ms.flag_row[r]));
        let fold = |values: &mut dyn Iterator<Item = f64>| {
            let r = values.fold(EMPTY, |r, v| (r.0.min(v), r.1.max(v)));
            (r.0 <= r.1).then_some(r)
        };
        let avg_chan = self.avg.map_or(1, |a| a.chan);
        match axis {
            Phase => Some((-180.0, 180.0)),
            Flag | FlagRow => Some((0.0, 1.0)),
            // Averaged intervals span the time bin, which can be longer than any row's.
            Interval if self.avg.is_some_and(|a| a.time > 0.0) => None,
            // Averaged values of these are within the range of the rows' values.
            _ if ms.nrow > 0 && axis.row_value(ms, 0).is_some() => fold(&mut rows().map(|r| axis.row_value(ms, r).unwrap())),
            Chan | Freq | Corr => {
                let mut used = vec![false; ms.dd_spw.len()];
                rows().for_each(|r| used[ms.ddid[r] as usize] = true);
                let mut values = Vec::new();
                for dd in (0..used.len()).filter(|&dd| used[dd]) {
                    let freqs = &ms.spw_freqs[ms.dd_spw[dd] as usize];
                    let nchan = freqs.len();
                    match axis {
                        Corr => {
                            let types = &ms.pol_corr_types[ms.dd_pol[dd] as usize];
                            values.extend(sel.corrs[dd].iter().map(|&p| types[p] as f64));
                        }
                        Freq => values.extend(sel.chans[dd].iter().map(|&c| freqs[c] / 1e9)),
                        // Averaged channel numbers: only whole bins (see average.rs).
                        _ => values.extend(sel.chans[dd].iter().filter_map(|&c| {
                            let out = if nchan >= avg_chan { c / avg_chan } else { 0 };
                            (out < (nchan / avg_chan).max(1)).then_some(out as f64)
                        })),
                    }
                }
                fold(&mut values.into_iter())
            }
            _ => None,
        }
    }

    /// Continuous color values are summed relative to this while binning
    /// (see `Grid::add_raw`), to keep f32 sums precise for values like TIME.
    fn c0(&self) -> f64 {
        self.caxis.and_then(|a| self.known_range(a)).map_or(0.0, |r| r.0)
    }

    /// At most how many panels there are (iteration values in the row selection).
    fn panel_estimate(&self) -> usize {
        let Some(it) = self.iter else { return 1 };
        let ms = &self.ms;
        let mut keys = std::collections::HashSet::new();
        for r in (0..ms.nrow).filter(|&r| self.sel.row_selected(ms, r)) {
            let types = &ms.pol_corr_types[ms.pol_of_row(r)];
            let corrs = &self.sel.corrs[ms.ddid[r] as usize];
            let corrs = if it == IterAxis::Corr { &corrs[..] } else { &corrs[..corrs.len().min(1)] };
            for &p in corrs {
                let (a, b) = it.keys(ms.nant(), ms.scan[r], ms.field[r], ms.spw_of_row(r), ms.ant1[r], ms.ant2[r], ms.time[r], types[p]);
                keys.insert(a);
                keys.extend(b);
            }
        }
        keys.len().max(1)
    }

    /// One streaming pass binning each panel's samples into growing grids
    /// of `n` x `n` cells (see grow.rs), with axis ranges known in advance
    /// where given: per correlation type with `by_corr`, otherwise one per
    /// panel. Returns the data ranges and, per panel (in `Ranges` order),
    /// its groups. Continuous color values are summed raw.
    #[allow(clippy::too_many_arguments)]
    fn bin_growing(
        &mut self,
        progress: Option<&Progress>,
        n: usize,
        known: (Option<Range>, Option<Range>),
        color: &ColorBy,
        c0: f64,
        by_corr: bool,
    ) -> Result<(Ranges, Vec<Vec<GridGroup>>)> {
        // Per panel: each correlation's group (index into the panel's list, by correlation type).
        type Panels = Vec<(Vec<usize>, Vec<GridGroup>)>;
        let init = || (Ranges::default(), Panels::new());
        let states = self.fold_points(progress, None, init, |(r, panels), x, y, c, key, f| {
            let i = r.add(x, y, c, key);
            if i == panels.len() {
                panels.push((vec![usize::MAX; 64], Vec::new()));
            }
            let (slots, groups) = &mut panels[i];
            let f = if by_corr { facet_corr(f) } else { 0 };
            if slots[f] == usize::MAX {
                slots[f] = groups.len();
                groups.push(GridGroup { facet: f, grids: vec![GrowGrid::new(n, known)], x: EMPTY, y: EMPTY, n: 0 });
            }
            let g = &mut groups[slots[f]];
            g.grids[0].add(x, y, c, color, c0);
            extend(&mut g.x, x);
            extend(&mut g.y, y);
            g.n += 1;
        })?;
        let mut all = Ranges::default();
        let mut per_panel: Vec<Vec<GridGroup>> = Vec::new();
        for (r, panels) in states {
            for (i, (_, groups)) in all.merge(r).into_iter().zip(panels) {
                if i == per_panel.len() {
                    per_panel.push(Vec::new());
                }
                for g in groups {
                    match per_panel[i].iter_mut().find(|h| h.facet == g.facet) {
                        Some(h) => {
                            h.grids.extend(g.grids);
                            (h.x, h.y, h.n) = (union(h.x, g.x), union(h.y, g.y), h.n + g.n);
                        }
                        None => per_panel[i].push(g),
                    }
                }
            }
        }
        Ok((all, per_panel))
    }

    /// Axis label, noting averaged channels.
    fn axis_label(&self, axis: Axis, dc: DataColumn, range: Range) -> String {
        if axis == Axis::Chan && self.avg.is_some_and(|a| a.chan > 1) {
            "Average Channel".into()
        } else {
            axis_label(axis, dc, range)
        }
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
                let label = self.axis_label(axis, self.cdc, crange);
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
        let (xl, yl) = (self.axis_label(self.xaxis, self.xdc, xr), self.axis_label(self.yaxis, self.ydc, yr));
        let short = |l: &str| l.split(" (").next().unwrap_or(l).to_string();
        let mut title = format!("{} vs. {}", short(&yl), short(&xl));
        if let ColorBy::Continuous { label, .. } | ColorBy::Categorical { label, .. } = color {
            title += &format!(", colored by {}", short(label));
        }
        (xl, yl, title)
    }
}

/// Make PNG plot(s) in one streaming pass, so memory use stays small. With
/// iteration there's one panel per iteration value, laid out `gridrows` x
/// `gridcols` per page, one PNG file per page.
///
/// When the metadata gives both axes' ranges (and there's no iteration),
/// samples are binned straight into the pixels. Otherwise they're binned on
/// fine grids that grow to fit the data (grow.rs), merged into the pixels
/// once the data ranges are known.
pub fn plot(req: &PlotRequest) -> Result<PlotSummary> {
    let _casacore = casacore_lock();
    let mut plan = Plan::new(req)?;
    // The kind of coloring (and the categories) is known before reading;
    // a continuous color axis's range isn't, so its values are summed raw.
    let pre = plan.color_by(EMPTY);
    let c0 = plan.c0();
    let size = (req.width, req.height);
    let layout = plan.layout;
    let known = match plan.iter {
        None => (plan.known_range(plan.xaxis), plan.known_range(plan.yaxis)),
        Some(_) => (None, None),
    };
    let frame = |axis: Axis, label: &str, range: Range| plot::AxisFrame { axis, label: label.to_string(), range: pad(range, axis) };

    let (ranges, mut specs, mut grids) = if let (Some(kx), Some(ky)) = known {
        let (xlabel, ylabel, title) = plan.labels(kx, ky, &pre);
        let spec = plot::PanelSpec { title, x: frame(plan.xaxis, &xlabel, kx), y: frame(plan.yaxis, &ylabel, ky) };
        let (w, h) = plot::panel_dims(size, None, &layout, std::slice::from_ref(&spec), &pre)?[0];
        let view = BinView { x: spec.x.range, y: spec.y.range, w: w as usize, h: h as usize };
        let (grids, ranges) = plan.bin_views(None, None, &[view], &HashMap::from([(0, 0)]), &pre, c0)?;
        (ranges, vec![spec], grids)
    } else {
        // Every thread keeps a grid per panel: as fine as 2 GB (at most) allows,
        // up to 4 cells per pixel. If that's coarser than 2 cells per pixel
        // (many panels), read the data twice instead: ranges, then pixels.
        let panels = plan.panel_estimate();
        let budget = memory_budget().min(2_000_000_000) / (panels * (rayon::current_num_threads() + 1) * 4 * (1 + pre.channels()));
        let panel_px = (req.width as usize / layout.cols).max(req.height as usize / layout.rows);
        let n = (4 * panel_px).min((budget as f64).sqrt() as usize).min(8192);
        if n < 2 * panel_px {
            return plot_two_passes(req, plan);
        }
        let (ranges, per_panel) = plan.bin_growing(None, n, known, &pre, c0, false)?;
        if ranges.n == 0 {
            bail!("the selection contains no unflagged data to plot");
        }
        let (xlabel, ylabel, title) = plan.labels(ranges.x, ranges.y, &pre);
        let keys = &ranges.index.keys;
        let mut order: Vec<usize> = (0..keys.len()).collect();
        order.sort_by_key(|&i| keys[i]);
        let it = &req.iteration;
        let specs: Vec<plot::PanelSpec> = order
            .iter()
            .map(|&i| {
                let (pxr, pyr) = ranges.panels[i];
                let xr = known.0.unwrap_or(if plan.iter.is_none() || it.xselfscale { ranges.x } else { pxr });
                let yr = known.1.unwrap_or(if plan.iter.is_none() || it.yselfscale { ranges.y } else { pyr });
                plot::PanelSpec {
                    title: plan.iter.map_or_else(|| title.clone(), |a| a.label(keys[i], &plan.ms)),
                    x: frame(plan.xaxis, &xlabel, xr),
                    y: frame(plan.yaxis, &ylabel, yr),
                }
            })
            .collect();
        let page_title = plan.iter.is_some().then_some(title.as_str());
        let dims = plot::panel_dims(size, page_title, &layout, &specs, &pre)?;
        let grids = order
            .par_iter()
            .zip(&specs)
            .zip(&dims)
            .map(|((&i, s), &(w, h))| merge_grids(&per_panel[i][0].grids, BinView { x: s.x.range, y: s.y.range, w: w as usize, h: h as usize }, &pre, c0))
            .collect();
        (ranges, specs, grids)
    };
    if ranges.n == 0 {
        bail!("the selection contains no unflagged data to plot");
    }
    let color = plan.color_by(ranges.c);
    grids.iter_mut().for_each(|g| g.normalize(&color, c0));
    let (_, _, title) = plan.labels(ranges.x, ranges.y, &color);
    if plan.iter.is_none() {
        specs[0].title = title.clone();
    }
    let page_title = plan.iter.is_some().then_some(title.as_str());
    let files = plot::draw_pages(&req.plotfile, size, page_title, &layout, &specs, &color, grids)?;
    Ok(PlotSummary { nsamples: ranges.n, xrange: ranges.x, yrange: ranges.y, color, warnings: plan.warnings, npanels: specs.len(), files })
}

/// `plot` for when growing grids would take too much memory: one pass for
/// the data ranges, then one binning straight into the pixels.
fn plot_two_passes(req: &PlotRequest, mut plan: Plan) -> Result<PlotSummary> {
    let pre = plan.color_by(EMPTY);
    let c0 = plan.c0();
    let ranges = plan.fold_points(None, None, Ranges::default, |r, x, y, c, key, _| {
        r.add(x, y, c, key);
    })?;
    let mut all = Ranges::default();
    ranges.into_iter().for_each(|r| {
        all.merge(r);
    });
    if all.n == 0 {
        bail!("the selection contains no unflagged data to plot");
    }
    let color = plan.color_by(all.c);
    let (xlabel, ylabel, title) = plan.labels(all.x, all.y, &color);
    let keys = &all.index.keys;
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by_key(|&i| keys[i]);
    let it = &req.iteration;
    let frame = |axis: Axis, label: &str, range: Range| plot::AxisFrame { axis, label: label.to_string(), range: pad(range, axis) };
    let specs: Vec<plot::PanelSpec> = order
        .iter()
        .map(|&i| {
            let (pxr, pyr) = all.panels[i];
            let xr = if plan.iter.is_none() || it.xselfscale { all.x } else { pxr };
            let yr = if plan.iter.is_none() || it.yselfscale { all.y } else { pyr };
            plot::PanelSpec {
                title: plan.iter.map_or_else(|| title.clone(), |a| a.label(keys[i], &plan.ms)),
                x: frame(plan.xaxis, &xlabel, xr),
                y: frame(plan.yaxis, &ylabel, yr),
            }
        })
        .collect();
    let size = (req.width, req.height);
    let page_title = plan.iter.is_some().then_some(title.as_str());
    let dims = plot::panel_dims(size, page_title, &plan.layout, &specs, &color)?;
    let views: Vec<BinView> =
        specs.iter().zip(&dims).map(|(s, &(w, h))| BinView { x: s.x.range, y: s.y.range, w: w as usize, h: h as usize }).collect();
    let panel_of: HashMap<i64, usize> = order.iter().enumerate().map(|(j, &i)| (keys[i], j)).collect();
    let (mut grids, _) = plan.bin_views(None, None, &views, &panel_of, &pre, c0)?;
    grids.iter_mut().for_each(|g| g.normalize(&color, c0));
    let files = plot::draw_pages(&req.plotfile, size, page_title, &plan.layout, &specs, &color, grids)?;
    Ok(PlotSummary { nsamples: all.n, xrange: all.x, yrange: all.y, color, warnings: plan.warnings, npanels: specs.len(), files })
}

/// One group of a panel's samples (a correlation, or all of them) as binned
/// by every thread, with the group's data ranges and sample count.
struct GridGroup {
    facet: Facet,
    grids: Vec<GrowGrid>,
    x: Range,
    y: Range,
    n: usize,
}

/// Merge every thread's growing grid of a panel into view `v`.
fn merge_grids(grids: &[GrowGrid], v: BinView, color: &ColorBy, c0: f64) -> Grid {
    let mut out = Grid::new(v.w, v.h, color.channels());
    grids.iter().for_each(|g| g.merge_into(&mut out, v, color, c0));
    out
}

/// A plot area to bin samples into: data ranges and pixel size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BinView {
    pub x: Range,
    pub y: Range,
    pub w: usize,
    pub h: usize,
}

impl BinView {
    /// Grid pixel of (x, y), or None outside the view. Row 0 is the top.
    #[inline]
    fn pixel(&self, x: f64, y: f64) -> Option<usize> {
        let fx = (x - self.x.0) / (self.x.1 - self.x.0) * self.w as f64;
        let fy = (y - self.y.0) / (self.y.1 - self.y.0) * self.h as f64;
        (fx >= 0.0 && fx < self.w as f64 && fy >= 0.0 && fy < self.h as f64)
            .then(|| (self.h - 1 - fy as usize) * self.w + fx as usize)
    }
}

impl Plan {
    /// One streaming pass binning each panel's samples into its views
    /// (`panel_of` maps iteration keys to indices into `views`; samples of
    /// other panels are skipped). Continuous color values are summed raw,
    /// relative to `c0` (see `Grid::normalize`). Also returns the data ranges.
    fn bin_views(
        &mut self,
        progress: Option<&Progress>,
        stop: Option<&(dyn Fn() -> bool + Sync)>,
        views: &[BinView],
        panel_of: &HashMap<i64, usize>,
        color: &ColorBy,
        c0: f64,
    ) -> Result<(Vec<Grid>, Ranges)> {
        let k = color.channels();
        let init = || (views.iter().map(|v| Grid::new(v.w, v.h, k)).collect::<Vec<_>>(), None::<(i64, Option<usize>)>, Ranges::default());
        let states = self.fold_points(progress, stop, init, |(grids, last, ranges), x, y, c, key, _| {
            ranges.add(x, y, c, key);
            let j = match *last {
                Some((k, j)) if k == key => j,
                _ => {
                    let j = panel_of.get(&key).copied();
                    *last = Some((key, j));
                    j
                }
            };
            if let Some(j) = j
                && let Some(px) = views[j].pixel(x, y)
            {
                grids[j].add_raw(px, c, color, c0);
            }
        })?;
        let mut per_view: Vec<Vec<Grid>> = views.iter().map(|_| Vec::new()).collect();
        let mut all = Ranges::default();
        for (grids, _, ranges) in states {
            all.merge(ranges);
            for (j, g) in grids.into_iter().enumerate() {
                per_view[j].push(g);
            }
        }
        let grids = per_view.iter().zip(views).map(|(g, v)| Grid::sum(g, v.w, v.h, k)).collect();
        Ok((grids, all))
    }
}

/// Data ranges of the plotted samples, overall and per panel.
struct Ranges {
    x: Range,
    y: Range,
    c: Range,
    n: u64,
    /// Panel of each iteration key, and each panel's (x, y) ranges.
    index: PanelIndex,
    panels: Vec<(Range, Range)>,
}

impl Default for Ranges {
    fn default() -> Self {
        Ranges { x: EMPTY, y: EMPTY, c: EMPTY, n: 0, index: PanelIndex::default(), panels: Vec::new() }
    }
}

impl Ranges {
    /// Count a sample of panel `key`; returns the panel's index.
    fn add(&mut self, x: f64, y: f64, c: f64, key: i64) -> usize {
        let (i, new) = self.index.index(key);
        if new {
            self.panels.push((EMPTY, EMPTY));
        }
        extend(&mut self.panels[i].0, x);
        extend(&mut self.panels[i].1, y);
        extend(&mut self.x, x);
        extend(&mut self.y, y);
        extend(&mut self.c, c);
        self.n += 1;
        i
    }

    /// Add another thread's ranges; returns, for each of its panels, the
    /// index of that panel here.
    fn merge(&mut self, other: Ranges) -> Vec<usize> {
        self.n += other.n;
        (self.x, self.y, self.c) = (union(self.x, other.x), union(self.y, other.y), union(self.c, other.c));
        other
            .index
            .keys
            .iter()
            .zip(&other.panels)
            .map(|(&key, &(xr, yr))| {
                let (i, new) = self.index.index(key);
                if new {
                    self.panels.push((EMPTY, EMPTY));
                }
                self.panels[i] = (union(self.panels[i].0, xr), union(self.panels[i].1, yr));
                i
            })
            .collect()
    }
}

/// Sample values as f32 offsets: (x, y), or (x, y, color) with a color axis.
enum Points {
    Xy(Vec<[f32; 2]>),
    Xyc(Vec<[f32; 3]>),
}

impl Points {
    fn new(with_color: bool) -> Self {
        if with_color { Points::Xyc(Vec::new()) } else { Points::Xy(Vec::new()) }
    }

    fn len(&self) -> usize {
        match self {
            Points::Xy(v) => v.len(),
            Points::Xyc(v) => v.len(),
        }
    }

    /// Sort by x, in parallel (`par`) or on the calling thread, and free spare capacity.
    fn sort(&mut self, par: bool) {
        let by_x = |a: &[f32], b: &[f32]| a[0].total_cmp(&b[0]);
        match (self, par) {
            (Points::Xy(v), true) => v.par_sort_unstable_by(|a, b| by_x(a, b)),
            (Points::Xy(v), false) => v.sort_unstable_by(|a, b| by_x(a, b)),
            (Points::Xyc(v), true) => v.par_sort_unstable_by(|a, b| by_x(a, b)),
            (Points::Xyc(v), false) => v.sort_unstable_by(|a, b| by_x(a, b)),
        }
    }

    fn shrink_to_fit(&mut self) {
        match self {
            Points::Xy(v) => v.shrink_to_fit(),
            Points::Xyc(v) => v.shrink_to_fit(),
        }
    }
}

/// Samples stored as f32 offsets from `offset` (8 bytes per sample, 12
/// with a color axis), without losing precision on large values like TIME,
/// sorted by x so a zoomed view only visits the samples inside its x range.
/// All of a chunk's samples are in one group (`facet`); `x` and `y` are
/// their data ranges.
struct Chunk {
    offset: (f64, f64, f64),
    points: Points,
    facet: Facet,
    x: Range,
    y: Range,
}

impl Chunk {
    /// A chunk whose offset is this first sample's values.
    fn new(x: f64, y: f64, c: f64, with_color: bool, facet: Facet) -> Self {
        Chunk { offset: (x, y, c), points: Points::new(with_color), facet, x: EMPTY, y: EMPTY }
    }

    /// Store a sample. With a categorical color axis (`first_category` is
    /// its first value), the color is stored as the sample's palette slot.
    fn push(&mut self, x: f64, y: f64, c: f64, first_category: Option<i64>) {
        let (ox, oy, oc) = self.offset;
        match &mut self.points {
            Points::Xy(v) => v.push([(x - ox) as f32, (y - oy) as f32]),
            Points::Xyc(v) => {
                let cv = match first_category {
                    Some(min) => color::palette_slot(c.round() as i64, min) as f32,
                    None => (c - oc) as f32,
                };
                v.push([(x - ox) as f32, (y - oy) as f32, cv]);
            }
        }
        extend(&mut self.x, x);
        extend(&mut self.y, y);
    }
}

/// A binned panel's samples inside `window` (x range, y range), kept in
/// memory after re-reading a zoomed-in view, so views inside it are binned
/// exactly without reading again.
struct Drill {
    window: (Range, Range),
    chunks: Vec<Arc<Chunk>>,
}

/// One correlation's samples of a binned panel: a fine grid, their data
/// ranges and count.
struct FacetGrid {
    facet: Facet,
    grid: Arc<Grid>,
    x: Range,
    y: Range,
    n: usize,
}

/// What a panel keeps of its samples.
enum PanelData {
    /// All of them, in x-sorted chunks (per loading thread and group).
    Points(Vec<Arc<Chunk>>),
    /// Too many samples to keep: a fine grid per correlation covering
    /// `view`, and their sum (`grid`).
    Overview { facets: Vec<FacetGrid>, grid: Grid, view: BinView },
}

/// One plot panel: the samples of one iteration value (or all of them).
pub struct Panel {
    pub key: i64,
    /// e.g. "Scan: 3"; empty without iteration.
    pub label: String,
    data: PanelData,
    n: usize,
    pub xrange: Range,
    pub yrange: Range,
}

impl Panel {
    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A panel of these chunks (None if there are no samples).
    fn of_chunks(key: i64, label: String, chunks: Vec<Arc<Chunk>>) -> Option<Panel> {
        let n: usize = chunks.iter().map(|c| c.points.len()).sum();
        let (xrange, yrange) = chunks.iter().fold((EMPTY, EMPTY), |(x, y), c| (union(x, c.x), union(y, c.y)));
        (n > 0).then_some(Panel { key, label, data: PanelData::Points(chunks), n, xrange, yrange })
    }

    /// A binned panel of these correlations' grids (None if there are no samples).
    fn of_grids(key: i64, label: String, facets: Vec<FacetGrid>, view: BinView) -> Option<Panel> {
        let n: usize = facets.iter().map(|f| f.n).sum();
        let (xrange, yrange) = facets.iter().fold((EMPTY, EMPTY), |(x, y), f| (union(x, f.x), union(y, f.y)));
        let k = facets.first().map_or(0, |f| f.grid.k);
        let grids: Vec<Grid> = facets.iter().map(|f| (*f.grid).clone()).collect();
        let grid = if grids.len() == 1 { grids.into_iter().next().unwrap() } else { Grid::sum(&grids, view.w, view.h, k) };
        (n > 0).then_some(Panel { key, label, data: PanelData::Overview { facets, grid, view }, n, xrange, yrange })
    }
}

/// A Plan kept to re-read the MS for zoomed-in views of binned panels.
struct KeptPlan(Option<Plan>);

// casacore objects have no thread affinity; the casacore lock is held
// whenever the plan is used, and when it's dropped.
unsafe impl Send for KeptPlan {}

impl Drop for KeptPlan {
    fn drop(&mut self) {
        let _casacore = casacore_lock();
        self.0.take();
    }
}

/// The selected samples, for fast re-binning when zooming: every sample in
/// memory when they fit, otherwise a fine grid per panel ("binned" panels),
/// and zooming in further than its resolution re-reads the MS (`refine`).
///
/// Samples are kept in groups by spw and correlation (binned: by
/// correlation), so a plot narrowed to some of them is made without
/// reading again (`narrowed`).
pub struct Samples {
    /// The panels shown, and all those loaded (the same when not narrowed).
    panels: Arc<Vec<Panel>>,
    loaded: Arc<Vec<Panel>>,
    pub xrange: Range,
    pub yrange: Range,
    pub xaxis: Axis,
    pub yaxis: Axis,
    pub color: ColorBy,
    pub xlabel: String,
    pub ylabel: String,
    pub title: String,
    pub warnings: Vec<String>,
    pub iterating: bool,
    /// Panel layout and shared ranges: display settings, changeable without reloading.
    display: Mutex<Display>,
    plan: Option<Arc<Mutex<KeptPlan>>>,
    /// Binned panels' samples around the last re-read views, by panel index.
    drills: Mutex<HashMap<usize, Arc<Drill>>>,
    /// The request the samples were read for, and that MS's metadata.
    base: PlotRequest,
    ms: Arc<MsMeta>,
    /// Whether groups are by spw too (not when binned or averaging across spws).
    by_spw: bool,
    /// The groups shown, when narrowed (indexed by `Facet`; None = all).
    shown: Option<Arc<Vec<bool>>>,
}

/// How panels are laid out and scaled (plotms gridrows/gridcols, x/yselfscale, shared axes).
#[derive(Clone, Copy, Debug)]
pub struct Display {
    pub layout: Layout,
    pub xselfscale: bool,
    pub yselfscale: bool,
}

impl Display {
    fn new(it: &IterArgs, iterating: bool, warnings: &mut Vec<String>) -> Self {
        Display { layout: Layout::new(it, iterating, warnings), xselfscale: it.xselfscale, yselfscale: it.yselfscale }
    }
}

impl Samples {
    pub fn load(req: &PlotRequest, progress: Option<&Progress>) -> Result<Self> {
        let casacore = casacore_lock();
        let mut plan = Plan::new(req)?;
        if let Some(p) = progress {
            p.total.store(plan.ms.nrow, Ordering::Relaxed);
        }
        let mut per_sample = if plan.caxis.is_some() { 12 } else { 8 };
        if plan.iter == Some(IterAxis::Antenna) {
            per_sample *= 2; // each sample is in two panels
        }
        let most = plan.max_samples() * per_sample;
        // In the GUI, read the selection's raw cells from the row cache when
        // it holds them; otherwise keep them while reading, if they fit
        // alongside the samples, for the next plot.
        let mut building = false;
        if reader::row_cache_on() {
            let Plan { ms, sel, reader, include_flagged, .. } = &mut plan;
            let want = |r: usize| sel.row_selected(ms, r) && (*include_flagged || !ms.flag_row[r]);
            if !reader.use_cache(ms, &want) {
                reader::drop_row_cache();
                if most + reader.cache_bytes(ms, &want) <= memory_budget() {
                    reader.start_cache(ms);
                    building = true;
                }
            }
        }
        let budget = memory_budget();
        let points = if most <= budget || building {
            let p = Self::load_points(&mut plan, progress, None)?;
            plan.reader.finish_cache(true);
            Some(p)
        } else if plan.avg.is_some() {
            // Averaging shrinks the data by an amount that's hard to predict: try, and stop if it's too much.
            match Self::load_points(&mut plan, progress, Some(budget / per_sample)) {
                Ok(p) => Some(p),
                Err(e) if e.is::<reader::Cancelled>() => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let binned = points.is_none();
        let (panels, cr) = match points {
            Some(p) => p,
            None => {
                plan.warnings.push(format!(
                    "the selected samples need more memory ({:.1} GB) than is available ({:.1} GB): showing them binned \
                     on a fine grid, and re-reading the data for views zoomed in beyond its resolution",
                    most as f64 / 1e9,
                    budget as f64 / 1e9
                ));
                Self::load_overview(&mut plan, progress, budget)?
            }
        };
        if panels.is_empty() {
            bail!("the selection contains no unflagged data to plot");
        }
        let union_of = |f: fn(&Panel) -> Range| panels.iter().map(f).fold(EMPTY, union);
        let (xr, yr) = (union_of(|p| p.xrange), union_of(|p| p.yrange));
        let color = plan.color_by(cr);
        let (xlabel, ylabel, title) = plan.labels(xr, yr, &color);
        let panels = Arc::new(panels);
        let mut s = Samples {
            loaded: panels.clone(),
            panels,
            xrange: xr,
            yrange: yr,
            xaxis: plan.xaxis,
            yaxis: plan.yaxis,
            color,
            xlabel,
            ylabel,
            title,
            warnings: std::mem::take(&mut plan.warnings),
            iterating: plan.iter.is_some(),
            display: Mutex::new(Display { layout: plan.layout, xselfscale: req.iteration.xselfscale, yselfscale: req.iteration.yselfscale }),
            plan: None,
            drills: Mutex::new(HashMap::new()),
            base: req.clone(),
            ms: plan.ms.clone(),
            by_spw: !binned && !plan.avg.is_some_and(|a| a.spw),
            shown: None,
        };
        if binned {
            s.plan = Some(Arc::new(Mutex::new(KeptPlan(Some(plan)))));
        } else {
            drop(plan);
        }
        drop(casacore);
        Ok(s)
    }

    /// Every sample, in memory, in chunks per thread, panel and group. With
    /// `limit`, stops (with `Cancelled`) once there are more samples than
    /// that. Returns the panels sorted by key and the color-axis range.
    fn load_points(plan: &mut Plan, progress: Option<&Progress>, limit: Option<usize>) -> Result<(Vec<Panel>, Range)> {
        let with_color = plan.caxis.is_some();
        // For a categorical color axis, store each sample's palette slot
        // instead of its value, so binning needs no per-sample arithmetic.
        let first_category = plan.caxis.filter(|a| a.is_categorical()).map(|a| plan.categories(a).first().map_or(0, |c| c.0));
        let nfacets = plan.ms.spw_freqs.len().max(1) * 64;
        struct Acc {
            index: PanelIndex,
            /// Per panel: chunk index of each group (by `Facet`), and the chunks.
            panels: Vec<(Vec<u32>, Vec<Chunk>)>,
            cr: Range,
            uncounted: usize,
        }
        let count = AtomicUsize::new(0);
        let over_limit = || limit.is_some_and(|l| count.load(Ordering::Relaxed) > l);
        let stop: &(dyn Fn() -> bool + Sync) = &over_limit;
        let init = || Acc { index: PanelIndex::default(), panels: Vec::new(), cr: EMPTY, uncounted: 0 };
        let states = plan.fold_points(progress, limit.map(|_| stop), init, |acc, x, y, c, key, f| {
            let (i, new) = acc.index.index(key);
            if new {
                acc.panels.push((vec![u32::MAX; nfacets], Vec::new()));
            }
            let (slots, chunks) = &mut acc.panels[i];
            if slots[f] == u32::MAX {
                slots[f] = chunks.len() as u32;
                chunks.push(Chunk::new(x, y, c, with_color, f));
            }
            chunks[slots[f] as usize].push(x, y, c, first_category);
            extend(&mut acc.cr, c);
            acc.uncounted += 1;
            if acc.uncounted == 1 << 16 {
                count.fetch_add(acc.uncounted, Ordering::Relaxed);
                acc.uncounted = 0;
            }
        })?;
        if over_limit() {
            return Err(reader::Cancelled.into());
        }
        if let Some(p) = progress {
            p.sorting.store(true, Ordering::Relaxed);
        }
        let mut index = PanelIndex::default();
        let mut panels: Vec<Vec<Chunk>> = Vec::new();
        let mut cr = EMPTY;
        for s in states {
            cr = union(cr, s.cr);
            for (&key, (_, chunks)) in s.index.keys.iter().zip(s.panels) {
                let (i, new) = index.index(key);
                if new {
                    panels.push(Vec::new());
                }
                panels[i].extend(chunks);
            }
        }
        // Many chunks: sort them in parallel; few: sort each in parallel.
        let mut chunks: Vec<&mut Chunk> = panels.iter_mut().flat_map(|p| p.iter_mut()).collect();
        let par = chunks.len() < rayon::current_num_threads();
        let sort = |c: &mut &mut Chunk| {
            c.points.sort(par);
            c.points.shrink_to_fit();
        };
        if par { chunks.iter_mut().for_each(sort) } else { chunks.par_iter_mut().for_each(sort) }

        let mut panels: Vec<Panel> = panels
            .into_iter()
            .zip(&index.keys)
            .filter_map(|(chunks, &key)| {
                let label = plan.iter.map_or_else(String::new, |it| it.label(key, &plan.ms));
                Panel::of_chunks(key, label, chunks.into_iter().map(Arc::new).collect())
            })
            .collect();
        panels.sort_by_key(|p| p.key);
        Ok((panels, cr))
    }

    /// Each panel's samples binned on grids (one per correlation) as fine
    /// as `budget` bytes allow, in one streaming pass (see grow.rs).
    fn load_overview(plan: &mut Plan, progress: Option<&Progress>, budget: usize) -> Result<(Vec<Panel>, Range)> {
        let pre = plan.color_by(EMPTY);
        let c0 = plan.c0();
        // Each reading thread has its own grids per panel and correlation,
        // then they're merged; each panel keeps one per correlation and their sum.
        let ncorr = plan.categories(Axis::Corr).len().max(1);
        let copies = (rayon::current_num_threads() + 1) * ncorr + 1;
        let cell = 4 * (1 + pre.channels());
        let side = ((budget / (plan.panel_estimate() * copies * cell)) as f64).sqrt().clamp(256.0, 8192.0) as usize;
        let known = match plan.iter {
            None => (plan.known_range(plan.xaxis), plan.known_range(plan.yaxis)),
            Some(_) => (None, None),
        };
        let (ranges, per_panel) = plan.bin_growing(progress, side, known, &pre, c0, true)?;
        if ranges.n == 0 {
            return Ok((Vec::new(), EMPTY));
        }
        let color = plan.color_by(ranges.c);
        let (xaxis, yaxis) = (plan.xaxis, plan.yaxis);
        let merged: Vec<(Vec<FacetGrid>, BinView)> = per_panel
            .into_par_iter()
            .zip(&ranges.panels)
            .map(|(groups, &(x, y))| {
                let view = BinView { x: pad(x, xaxis), y: pad(y, yaxis), w: side, h: side };
                let facets = groups
                    .into_iter()
                    .map(|g| {
                        let mut grid = merge_grids(&g.grids, view, &pre, c0);
                        grid.normalize(&color, c0);
                        FacetGrid { facet: g.facet, grid: Arc::new(grid), x: g.x, y: g.y, n: g.n }
                    })
                    .collect();
                (facets, view)
            })
            .collect();
        let mut panels: Vec<Panel> = merged
            .into_iter()
            .zip(&ranges.index.keys)
            .filter_map(|((facets, view), &key)| {
                Panel::of_grids(key, plan.iter.map_or_else(String::new, |it| it.label(key, &plan.ms)), facets, view)
            })
            .collect();
        panels.sort_by_key(|p| p.key);
        Ok((panels, ranges.c))
    }

    /// The same plot narrowed to a subset of what's loaded, made without
    /// reading: when `req` differs from the loaded request only in its
    /// correlation selection (and, unless the panels are binned or averaged
    /// across spws, its spw selection), selecting whole spws already loaded,
    /// with the same channels. None when that's not the case, or nothing
    /// would be left (load it instead).
    pub fn narrowed(&self, req: &PlotRequest) -> Option<Samples> {
        let base = &self.base;
        let mut same = req.clone();
        same.selection.correlation = base.selection.correlation.clone();
        if self.by_spw {
            same.selection.spw = base.selection.spw.clone();
        }
        same.iteration = IterArgs { iteraxis: req.iteration.iteraxis.clone(), ..base.iteration.clone() };
        if same != *base {
            return None;
        }
        let ms = &*self.ms;
        let (old, new) = (Selection::new(&base.selection, ms).ok()?, Selection::new(&req.selection, ms).ok()?);
        // The groups the new selection wants; each spw's channels must be as loaded.
        let mut keep = vec![false; ms.spw_freqs.len().max(1) * 64];
        for dd in 0..ms.dd_spw.len() {
            if new.chans[dd].is_empty() || new.corrs[dd].is_empty() {
                continue;
            }
            if new.chans[dd] != old.chans[dd] {
                return None;
            }
            let types = &ms.pol_corr_types[ms.dd_pol[dd] as usize];
            for &p in &new.corrs[dd] {
                if !old.corrs[dd].contains(&p) {
                    return None;
                }
                keep[if self.by_spw { facet(ms.dd_spw[dd] as usize, types[p]) } else { facet_corr(facet(0, types[p])) }] = true;
            }
        }
        let panels: Vec<Panel> = self
            .loaded
            .iter()
            .filter_map(|p| match &p.data {
                PanelData::Points(chunks) => {
                    Panel::of_chunks(p.key, p.label.clone(), chunks.iter().filter(|c| keep[c.facet]).cloned().collect())
                }
                PanelData::Overview { facets, view, .. } => {
                    let facets = facets
                        .iter()
                        .filter(|f| keep[f.facet])
                        .map(|f| FacetGrid { facet: f.facet, grid: f.grid.clone(), x: f.x, y: f.y, n: f.n })
                        .collect();
                    Panel::of_grids(p.key, p.label.clone(), facets, *view)
                }
            })
            .collect();
        if panels.is_empty() {
            return None;
        }
        let union_of = |f: fn(&Panel) -> Range| panels.iter().map(f).fold(EMPTY, union);
        Some(Samples {
            xrange: union_of(|p| p.xrange),
            yrange: union_of(|p| p.yrange),
            panels: Arc::new(panels),
            loaded: self.loaded.clone(),
            xaxis: self.xaxis,
            yaxis: self.yaxis,
            color: self.color.clone(),
            xlabel: self.xlabel.clone(),
            ylabel: self.ylabel.clone(),
            title: self.title.clone(),
            warnings: self.warnings.clone(),
            iterating: self.iterating,
            display: Mutex::new(self.display()),
            plan: self.plan.clone(),
            drills: Mutex::new(HashMap::new()),
            base: self.base.clone(),
            ms: self.ms.clone(),
            by_spw: self.by_spw,
            shown: Some(Arc::new(keep)),
        })
    }

    /// Total samples over all panels.
    pub fn len(&self) -> usize {
        self.panels.iter().map(Panel::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The current panel layout and scaling.
    pub fn display(&self) -> Display {
        *self.display.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Change the panel layout and scaling (the grid and selfscale options
    /// of `it`; its iteration axis is ignored). Returns any warnings.
    pub fn set_display(&self, it: &IterArgs) -> Vec<String> {
        let mut warnings = Vec::new();
        *self.display.lock().unwrap_or_else(|e| e.into_inner()) = Display::new(it, self.iterating, &mut warnings);
        warnings
    }

    /// Whether the panels are binned (too many samples to keep in memory).
    pub fn binned(&self) -> bool {
        self.plan.is_some()
    }

    pub fn panels(&self) -> &[Panel] {
        &self.panels
    }

    /// Panel `i`'s full (padded) plot ranges: its own data ranges, or the
    /// overall ones with selfscale (or without iteration).
    pub fn panel_ranges(&self, i: usize) -> (Range, Range) {
        let p = &self.panels[i];
        let d = self.display();
        let x = if !self.iterating || d.xselfscale { self.xrange } else { p.xrange };
        let y = if !self.iterating || d.yselfscale { self.yrange } else { p.yrange };
        (pad(x, self.xaxis), pad(y, self.yaxis))
    }

    /// Bin panel `i`'s samples into a `w` x `h` grid covering `xr` x `yr`
    /// (row 0 at the top), in parallel. Samples outside the view are skipped.
    /// A binned panel is resampled from its grid (see `needs_refine`).
    pub fn bin(&self, i: usize, xr: Range, yr: Range, w: usize, h: usize) -> Grid {
        let view = BinView { x: xr, y: yr, w, h };
        match &self.panels[i].data {
            PanelData::Points(chunks) => match chunks.first().map(|c| &c.points) {
                Some(Points::Xyc(_)) => self.bin_chunks::<3>(chunks, view),
                _ => self.bin_chunks::<2>(chunks, view),
            },
            PanelData::Overview { grid, view: src, .. } => match self.drill(i, view) {
                Some(d) => match d.chunks.first().map(|c| &c.points) {
                    Some(Points::Xyc(_)) => self.bin_chunks::<3>(&d.chunks, view),
                    _ => self.bin_chunks::<2>(&d.chunks, view),
                },
                None => resample(grid, *src, view),
            },
        }
    }

    /// The kept samples of binned panel `i` around a re-read view, if
    /// they cover view `v`.
    fn drill(&self, i: usize, v: BinView) -> Option<Arc<Drill>> {
        let drills = self.drills.lock().unwrap_or_else(|e| e.into_inner());
        let d = drills.get(&i)?;
        let inside = |r: Range, w: Range| r.0 >= w.0 && r.1 <= w.1;
        (inside(v.x, d.window.0) && inside(v.y, d.window.1)).then(|| d.clone())
    }

    /// Whether `bin` shows panel `i` coarser than this view's pixels, so
    /// `refine` should re-read the data.
    pub fn needs_refine(&self, i: usize, xr: Range, yr: Range, w: usize, h: usize) -> bool {
        match &self.panels[i].data {
            PanelData::Points(_) => false,
            PanelData::Overview { view: src, .. } => {
                let cells = |r: Range, s: Range, n: usize| (r.1 - r.0) / (s.1 - s.0) * n as f64;
                let coarse = cells(xr, src.x, src.w) < w as f64 || cells(yr, src.y, src.h) < h as f64;
                coarse && self.drill(i, BinView { x: xr, y: yr, w, h }).is_none()
            }
        }
    }

    /// Bin binned panels' samples into views (panel index, view) by
    /// re-reading the MS: one pass for all of them, skipping rows that can't
    /// be in any of the views. `stop` can cancel it (a `Cancelled` error).
    ///
    /// The samples around each view (a window twice its size) are kept in
    /// memory too, if they fit in half the memory budget, replacing those
    /// kept before: views inside that window then bin exactly from memory.
    pub fn refine(
        &self,
        views: &[(usize, BinView)],
        progress: Option<&Progress>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Vec<Grid>> {
        let Some(kept) = &self.plan else { bail!("these samples are all in memory") };
        let _casacore = casacore_lock();
        let mut kept = kept.lock().unwrap_or_else(|e| e.into_inner());
        let plan = kept.0.as_mut().expect("kept until dropped");
        if let Some(p) = progress {
            p.total.store(plan.ms.nrow, Ordering::Relaxed);
        }
        let grow = |r: Range| (r.0 - (r.1 - r.0) / 2.0, r.1 + (r.1 - r.0) / 2.0);
        let windows: Vec<(Range, Range)> = views.iter().map(|(_, v)| (grow(v.x), grow(v.y))).collect();
        // Averaging bins span rows (whose times start the bins), so with averaging every row is read.
        if plan.avg.is_none() {
            let window = |f: fn(&(Range, Range)) -> Range| windows.iter().map(f).fold(EMPTY, union);
            plan.windows = vec![(plan.xaxis, window(|w| w.0)), (plan.yaxis, window(|w| w.1))];
        }
        let panel_of: HashMap<i64, usize> = views.iter().enumerate().map(|(j, (i, _))| (self.panels[*i].key, j)).collect();
        let c0 = plan.c0();
        let with_color = plan.caxis.is_some();
        let first_category = match &self.color {
            ColorBy::Categorical { values, .. } => Some(values.first().map_or(0, |v| v.0)),
            _ => None,
        };
        let per_sample = if with_color { 12 } else { 8 };
        let limit = memory_budget() / 2 / per_sample;
        let count = AtomicUsize::new(0);
        let k = self.color.channels();
        struct Acc {
            grids: Vec<Grid>,
            kept: Vec<Option<Chunk>>,
            last: Option<(i64, Option<usize>)>,
            uncounted: usize,
        }
        let init = || Acc {
            grids: views.iter().map(|(_, v)| Grid::new(v.w, v.h, k)).collect(),
            kept: views.iter().map(|_| None).collect(),
            last: None,
            uncounted: 0,
        };
        let shown = self.shown.as_deref();
        let states = plan.fold_points(progress, Some(stop), init, |acc, x, y, c, key, f| {
            // Binned panels are grouped by correlation only.
            if shown.is_some_and(|s| !s[facet_corr(f)]) {
                return;
            }
            let j = match acc.last {
                Some((k, j)) if k == key => j,
                _ => {
                    let j = panel_of.get(&key).copied();
                    acc.last = Some((key, j));
                    j
                }
            };
            let Some(j) = j else { return };
            if let Some(px) = views[j].1.pixel(x, y) {
                acc.grids[j].add_raw(px, c, &self.color, c0);
            }
            let (wx, wy) = windows[j];
            if x >= wx.0 && x <= wx.1 && y >= wy.0 && y <= wy.1 && count.load(Ordering::Relaxed) <= limit {
                acc.kept[j].get_or_insert_with(|| Chunk::new(x, y, c, with_color, 0)).push(x, y, c, first_category);
                acc.uncounted += 1;
                if acc.uncounted == 1 << 16 {
                    count.fetch_add(acc.uncounted, Ordering::Relaxed);
                    acc.uncounted = 0;
                }
            }
        });
        plan.windows.clear();
        let states = states?;
        let fits = count.load(Ordering::Relaxed) <= limit;
        let mut per_view: Vec<(Vec<Grid>, Vec<Chunk>)> = views.iter().map(|_| (Vec::new(), Vec::new())).collect();
        for acc in states {
            for (j, (g, chunk)) in acc.grids.into_iter().zip(acc.kept).enumerate() {
                per_view[j].0.push(g);
                per_view[j].1.extend(chunk.filter(|_| fits));
            }
        }
        let mut drills = HashMap::new();
        let grids = per_view
            .into_iter()
            .zip(views)
            .zip(windows)
            .map(|(((grids, mut chunks), &(i, v)), window)| {
                if fits {
                    chunks.par_iter_mut().for_each(|c| {
                        c.points.sort(false);
                        c.points.shrink_to_fit();
                    });
                    drills.insert(i, Arc::new(Drill { window, chunks: chunks.into_iter().map(Arc::new).collect() }));
                }
                let mut g = Grid::sum(&grids, v.w, v.h, k);
                g.normalize(&self.color, c0);
                g
            })
            .collect();
        *self.drills.lock().unwrap_or_else(|e| e.into_inner()) = drills;
        Ok(grids)
    }

    /// Write panels as one PNG page of `size` pixels, laid out like the
    /// window's pages: each `(panel index, x range, y range)` shows that
    /// panel over that view. Binned panels zoomed in beyond their grid are
    /// re-read from the MS, so the image is exact.
    pub fn save_png(&self, path: &std::path::Path, size: (u32, u32), views: &[(usize, Range, Range)]) -> Result<()> {
        let specs: Vec<plot::PanelSpec> = views
            .iter()
            .map(|&(i, x, y)| plot::PanelSpec {
                title: if self.iterating { self.panels[i].label.clone() } else { self.title.clone() },
                x: plot::AxisFrame { axis: self.xaxis, label: self.xlabel.clone(), range: x },
                y: plot::AxisFrame { axis: self.yaxis, label: self.ylabel.clone(), range: y },
            })
            .collect();
        let page_title = self.iterating.then_some(self.title.as_str());
        let layout = self.display().layout;
        let dims = plot::panel_dims(size, page_title, &layout, &specs, &self.color)?;
        let bins: Vec<(usize, BinView)> =
            views.iter().zip(&dims).map(|(&(i, x, y), &(w, h))| (i, BinView { x, y, w: w as usize, h: h as usize })).collect();
        let coarse: Vec<(usize, BinView)> = bins.iter().copied().filter(|&(i, v)| self.needs_refine(i, v.x, v.y, v.w, v.h)).collect();
        let mut refined = if coarse.is_empty() { Vec::new() } else { self.refine(&coarse, None, &|| false)? }.into_iter();
        let grids = bins
            .iter()
            .map(|&(i, v)| match self.needs_refine(i, v.x, v.y, v.w, v.h) {
                true => refined.next().context("missing re-read view"),
                false => Ok(self.bin(i, v.x, v.y, v.w, v.h)),
            })
            .collect::<Result<Vec<_>>>()?;
        plot::draw_pages(path, size, page_title, &layout, &specs, &self.color, grids)?;
        Ok(())
    }

    fn bin_chunks<const N: usize>(&self, chunks: &[Arc<Chunk>], v: BinView) -> Grid
    where
        Points: AsPoints<N>,
    {
        // Only the samples inside the x range (they're sorted by x).
        let pieces: Vec<Piece<N>> = chunks
            .iter()
            .map(|c| {
                let all = <Points as AsPoints<N>>::as_points(&c.points);
                let (rel0, rel1) = (v.x.0 - c.offset.0, v.x.1 - c.offset.0);
                let lo = all.partition_point(|p| (p[0] as f64) < rel0);
                let hi = all.partition_point(|p| (p[0] as f64) < rel1);
                (&all[lo..hi], c.offset)
            })
            .collect();
        let k = self.color.channels();
        // The coloring mode is chosen once here, so each inner loop is specialized.
        match &self.color {
            ColorBy::Density => accumulate(&pieces, v, k, |g, i, _, _| g.counts[i] += 1),
            ColorBy::Continuous { range, .. } => {
                // t = (value - range.0) / span, with value = p[2] + offset.
                let inv = if range.1 > range.0 { 1.0 / (range.1 - range.0) } else { 0.0 };
                accumulate(&pieces, v, k, |g, i, p, off| {
                    g.counts[i] += 1;
                    g.sums[i] += ((p[N - 1] as f64 - (range.0 - off.2)) * inv).clamp(0.0, 1.0) as f32;
                })
            }
            ColorBy::Categorical { .. } => {
                let pal = color::PALETTE.map(|c| c.map(|v| v as f32));
                accumulate(&pieces, v, k, |g, i, p, _| {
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

/// The samples of `Points` as fixed-size arrays (empty for the other variant).
trait AsPoints<const N: usize> {
    fn as_points(&self) -> &[[f32; N]];
}

impl AsPoints<2> for Points {
    fn as_points(&self) -> &[[f32; 2]] {
        match self {
            Points::Xy(v) => v,
            Points::Xyc(_) => &[],
        }
    }
}

impl AsPoints<3> for Points {
    fn as_points(&self) -> &[[f32; 3]] {
        match self {
            Points::Xyc(v) => v,
            Points::Xy(_) => &[],
        }
    }
}

/// Some x-sorted samples and the offset they're stored relative to.
type Piece<'a, const N: usize> = (&'a [[f32; N]], (f64, f64, f64));

/// Bin `pieces` (samples and their offset) into the view's grid, calling
/// `add(grid, pixel, point, offset)` for each point in view.
///
/// One share of the samples (and so one private grid) per thread: grids are
/// megabytes, so making more of them costs more than the binning itself.
/// Grids are column-major because x-sorted samples fill them column by column.
fn accumulate<const N: usize>(
    pieces: &[Piece<N>],
    v: BinView,
    k: usize,
    add: impl Fn(&mut Grid, usize, &[f32; N], (f64, f64, f64)) + Sync,
) -> Grid {
    let (w, h) = (v.w, v.h);
    let total: usize = pieces.iter().map(|p| p.0.len()).sum();
    let share = total.div_ceil(rayon::current_num_threads()).max(1);
    let mut shares: Vec<Vec<Piece<N>>> = vec![Vec::new()];
    let mut room = share;
    for &(mut pts, off) in pieces {
        while !pts.is_empty() {
            if room == 0 {
                shares.push(Vec::new());
                room = share;
            }
            let n = room.min(pts.len());
            shares.last_mut().unwrap().push((&pts[..n], off));
            pts = &pts[n..];
            room -= n;
        }
    }
    let (sx, sy) = (w as f64 / (v.x.1 - v.x.0), h as f64 / (v.y.1 - v.y.0));
    let (wf, hf) = (w as f64, h as f64);
    let grids: Vec<Grid> = shares
        .par_iter()
        .map(|share| {
            let mut grid = Grid::new(w, h, k);
            for &(pts, off) in share {
                let (ox, oy) = (off.0 - v.x.0, off.1 - v.y.0);
                for p in pts {
                    let (fx, fy) = ((p[0] as f64 + ox) * sx, (p[1] as f64 + oy) * sy);
                    if fx >= 0.0 && fx < wf && fy >= 0.0 && fy < hf {
                        // SAFETY: both are finite and within [0, w) / [0, h) after the check above.
                        let (px, py) = unsafe { (fx.to_int_unchecked::<usize>(), fy.to_int_unchecked::<usize>()) };
                        add(&mut grid, px * h + (h - 1 - py), p, off);
                    }
                }
            }
            grid
        })
        .collect();
    Grid::sum(&grids, w, h, k).from_col_major()
}

/// Resample a fine grid covering `src` into view `v`. Each output pixel
/// sums the cells whose centers fall in it or, where cells are bigger than
/// pixels, takes the cell under its center.
fn resample(grid: &Grid, src: BinView, v: BinView) -> Grid {
    let k = grid.k;
    // For each output pixel along one axis (counted from the low end): the
    // range of source cells (also from the low end) it covers.
    let spans = |n: usize, r: Range, cells: usize, s: Range| -> Vec<(usize, usize)> {
        let (pw, cw) = ((r.1 - r.0) / n as f64, (s.1 - s.0) / cells as f64);
        (0..n)
            .map(|i| {
                let lo = r.0 + i as f64 * pw;
                let cell = |x: f64| ((x - s.0) / cw - 0.5).ceil().clamp(0.0, cells as f64) as usize;
                let (a, b) = (cell(lo), cell(lo + pw));
                if a < b {
                    (a, b)
                } else {
                    let c = ((lo + pw / 2.0 - s.0) / cw).floor();
                    if c >= 0.0 && c < cells as f64 { (c as usize, c as usize + 1) } else { (0, 0) }
                }
            })
            .collect()
    };
    let (xs, ys) = (spans(v.w, v.x, src.w, src.x), spans(v.h, v.y, src.h, src.y));
    let rows: Vec<(Vec<u32>, Vec<f32>)> = (0..v.h)
        .into_par_iter()
        .map(|row| {
            let (y0, y1) = ys[v.h - 1 - row];
            let mut counts = vec![0u32; v.w];
            let mut sums = vec![0f32; v.w * k];
            for (px, &(x0, x1)) in xs.iter().enumerate() {
                for cy in y0..y1 {
                    let base = (src.h - 1 - cy) * src.w;
                    for cx in x0..x1 {
                        counts[px] += grid.counts[base + cx];
                        for j in 0..k {
                            sums[px * k + j] += grid.sums[(base + cx) * k + j];
                        }
                    }
                }
            }
            (counts, sums)
        })
        .collect();
    let mut out = Grid::new(v.w, v.h, k);
    for (row, (c, s)) in rows.into_iter().enumerate() {
        out.counts[row * v.w..(row + 1) * v.w].copy_from_slice(&c);
        out.sums[row * v.w * k..(row + 1) * v.w * k].copy_from_slice(&s);
    }
    out
}

/// casacore isn't thread-safe: everything that opens or reads tables holds this.
static CASACORE: Mutex<()> = Mutex::new(());

fn casacore_lock() -> MutexGuard<'static, ()> {
    CASACORE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes the in-memory samples may use: `RUSTYMS_MAX_MEMORY` (in GB) if
/// set, else 40% of the available memory.
fn memory_budget() -> usize {
    if let Some(gb) = std::env::var("RUSTYMS_MAX_MEMORY").ok().and_then(|s| s.trim().parse::<f64>().ok()) {
        return (gb * 1e9) as usize;
    }
    let available_kb = std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
        s.lines().find_map(|l| l.strip_prefix("MemAvailable:")?.trim().strip_suffix("kB")?.trim().parse::<usize>().ok())
    });
    available_kb.map_or(4_000_000_000, |kb| kb * 1024 / 5 * 2)
}

fn union(a: Range, b: Range) -> Range {
    (a.0.min(b.0), a.1.max(b.1))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(points: &[(f64, f64)]) -> Samples {
        let offset = points[0];
        let mut xy: Vec<[f32; 2]> = points.iter().map(|&(x, y)| [(x - offset.0) as f32, (y - offset.1) as f32]).collect();
        xy.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
        let chunk = Arc::new(Chunk { offset: (offset.0, offset.1, 0.0), points: Points::Xy(xy), facet: 0, x: EMPTY, y: EMPTY });
        Samples {
            loaded: Arc::new(Vec::new()),
            panels: Arc::new(vec![Panel {
                key: 0,
                label: String::new(),
                n: points.len(),
                data: PanelData::Points(vec![chunk]),
                xrange: (0.0, 0.0),
                yrange: (0.0, 0.0),
            }]),
            xrange: (0.0, 0.0),
            yrange: (0.0, 0.0),
            xaxis: Axis::Time,
            yaxis: Axis::Amp,
            color: ColorBy::Density,
            xlabel: String::new(),
            ylabel: String::new(),
            title: String::new(),
            warnings: Vec::new(),
            iterating: false,
            display: Mutex::new(Display { layout: Layout { rows: 1, cols: 1, xshared: false, yshared: false }, xselfscale: false, yselfscale: false }),
            drills: Mutex::new(HashMap::new()),
            plan: None,
            base: PlotRequest {
                vis: "test.ms".into(),
                xaxis: "time".into(),
                yaxis: "amp".into(),
                xdatacolumn: "data".into(),
                ydatacolumn: "data".into(),
                coloraxis: String::new(),
                selection: Default::default(),
                averaging: Default::default(),
                iteration: Default::default(),
                plotfile: "test.png".into(),
                width: 0,
                height: 0,
            },
            ms: Arc::new(MsMeta::default()),
            by_spw: true,
            shown: None,
        }
    }

    #[test]
    fn bin_places_points_and_skips_outside() {
        // Large x values like MJD seconds, stored as offsets.
        let t0 = 5.27e9;
        let s = samples(&[(t0 + 0.5, 0.5), (t0 + 3.5, 1.5), (t0 + 3.5, 1.5), (t0 + 9.0, 0.5), (t0 - 1.0, 0.5)]);
        // 4 x 2 pixels over x in [t0, t0+4), y in [0, 2).
        let g = s.bin(0, (t0, t0 + 4.0), (0.0, 2.0), 4, 2);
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
            Arc::get_mut(&mut s.panels).unwrap()[0].data = PanelData::Points(vec![Arc::new(Chunk { offset, points: Points::Xyc(xyc), facet: 0, x: EMPTY, y: EMPTY })]);
            s.color = color.clone();
            let mem = s.bin(0, (0.0, 2.0), (0.0, 2.0), 2, 2);
            assert_eq!(mem.counts, stream.counts);
            assert_eq!(color.rgba(&mem), color.rgba(&stream));
        }
    }

    /// Samples split over several chunks with different offsets bin like one chunk.
    #[test]
    fn chunks_bin_like_one() {
        let t0 = 5.27e9;
        let pts: Vec<(f64, f64)> = (0..1000).map(|i| (t0 + 0.013 + (i * 37 % 1000) as f64 / 250.0, 0.0013 + (i * 91 % 1000) as f64 / 500.0)).collect();
        let one = samples(&pts);
        let mut split = samples(&pts);
        let chunks = pts
            .chunks(300)
            .map(|c| {
                let off = (c[0].0, c[0].1, 0.0);
                let mut xy: Vec<[f32; 2]> = c.iter().map(|&(x, y)| [(x - off.0) as f32, (y - off.1) as f32]).collect();
                xy.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
                Arc::new(Chunk { offset: off, points: Points::Xy(xy), facet: 0, x: EMPTY, y: EMPTY })
            })
            .collect();
        Arc::get_mut(&mut split.panels).unwrap()[0].data = PanelData::Points(chunks);
        for xr in [(t0, t0 + 4.0), (t0 + 1.0, t0 + 2.5)] {
            assert_eq!(one.bin(0, xr, (0.0, 2.0), 40, 20).counts, split.bin(0, xr, (0.0, 2.0), 40, 20).counts);
        }
    }

    /// Resampling a fine grid: downsampling sums cells, upsampling repeats them.
    #[test]
    fn resample_sums_and_repeats_cells() {
        // 4 x 4 cells over [0, 4) x [0, 4), count = 1 + cell index (row 0 at the top).
        let src = BinView { x: (0.0, 4.0), y: (0.0, 4.0), w: 4, h: 4 };
        let mut g = Grid::new(4, 4, 0);
        g.counts = (1..=16).collect();
        // Down to 2 x 2: each pixel sums a 2 x 2 block.
        let down = resample(&g, src, BinView { w: 2, h: 2, ..src });
        assert_eq!(down.counts, vec![1 + 2 + 5 + 6, 3 + 4 + 7 + 8, 9 + 10 + 13 + 14, 11 + 12 + 15 + 16]);
        // The bottom-left cell (count 13) zoomed to 2 x 2 pixels: all 13.
        let up = resample(&g, src, BinView { x: (0.0, 1.0), y: (0.0, 1.0), w: 2, h: 2 });
        assert_eq!(up.counts, vec![13; 4]);
        // Outside the grid: nothing.
        let out = resample(&g, src, BinView { x: (5.0, 6.0), y: (0.0, 1.0), w: 2, h: 2 });
        assert_eq!(out.counts, vec![0; 4]);
    }
}
