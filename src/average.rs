//! Averaging over time, channels and spectral windows, following plotms
//! (and mstransform, which plotms's averaging is modeled on).
//!
//! Samples are grouped into bins by baseline, feed pair, spw (unless avgspw),
//! scan and field (unless avgscan/avgfield with avgtime) and time bin (or the
//! exact time without avgtime). As in mstransform, a time bin starts at the
//! first time not in the previous bin and takes times less than avgtime after
//! it. Within a bin, samples are combined per output channel
//! (`chan / avgchannel`, dropping leftover channels that don't fill a whole
//! bin) and correlation type:
//! - visibilities are averaged per column with weights: WEIGHT_SPECTRUM
//!   (falling back to WEIGHT) for CORRECTED_DATA, 1/SIGMA_SPECTRUM² (falling
//!   back to 1/SIGMA²) for DATA and MODEL_DATA. Vector averaging combines the
//!   complex values; scalar averaging averages each axis value instead.
//! - if a bin has any unflagged samples, only those are averaged; otherwise
//!   the result is flagged (and only plotted on flag axes).
//! - weight axes show sums; scan, field, spw, row, etc. come from the bin's
//!   first row; time, UVW and frequency are means.

use crate::axis::{Axis, RowData, value};
use crate::datacol::{Column, DataColumn};
use crate::ms::MsMeta;
use crate::select::Selection;
use crate::{Progress, RowReader};
use anyhow::{Context, Result, bail};
use rubbl_casatables::Complex;
use std::collections::HashMap;
use std::sync::atomic::Ordering;

const C_M_PER_S: f64 = 299_792_458.0;

/// Averaging options, mirroring plotms.
#[derive(Clone, Debug, Default)]
pub struct AvgArgs {
    /// Seconds to average together ("" = no time averaging).
    pub avgtime: String,
    /// Number of channels to average together ("" or "1" = none).
    pub avgchannel: String,
    /// With avgtime: average across scan boundaries.
    pub avgscan: bool,
    /// With avgtime: average across field boundaries.
    pub avgfield: bool,
    /// Average matching channel numbers across spectral windows.
    pub avgspw: bool,
    /// Average amplitudes, phases, etc. instead of complex values.
    pub scalar: bool,
}

/// Parsed averaging options; only built when some averaging is on.
#[derive(Clone, Copy, Debug)]
pub struct Averaging {
    pub time: f64,
    pub chan: usize,
    pub scan: bool,
    pub field: bool,
    pub spw: bool,
    pub scalar: bool,
}

impl Averaging {
    pub fn parse(a: &AvgArgs) -> Result<Option<Self>> {
        let time = match a.avgtime.trim().trim_end_matches('s') {
            "" => 0.0,
            s => s.parse::<f64>().with_context(|| format!("bad avgtime '{}' (seconds)", a.avgtime))?,
        };
        let chan = match a.avgchannel.trim() {
            "" => 1,
            s => s.parse::<usize>().with_context(|| format!("bad avgchannel '{s}' (number of channels)"))?,
        };
        if !time.is_finite() || time < 0.0 || chan == 0 {
            bail!("avgtime must be >= 0 seconds and avgchannel >= 1");
        }
        let on = time > 0.0 || chan > 1 || a.avgspw;
        Ok(on.then_some(Averaging {
            time,
            chan,
            scan: a.avgscan && time > 0.0,
            field: a.avgfield && time > 0.0,
            spw: a.avgspw,
            scalar: a.scalar,
        }))
    }

    /// plotms can't plot weight axes with spw or scalar averaging.
    pub fn check_axis(&self, axis: Axis) -> Result<()> {
        let weight = matches!(axis, Axis::Wt | Axis::WtAmp | Axis::WtSp | Axis::Sigma | Axis::SigmaSp);
        if weight && (self.spw || self.scalar) {
            bail!("weight axes can't be plotted with spw or scalar averaging");
        }
        Ok(())
    }
}

/// Weight of a sample of `col` when averaging.
fn weight(col: Column, row: &RowData, i: usize, corr: usize) -> f64 {
    let w = match col {
        Column::Corrected => {
            if row.wtsp.is_empty() { row.weight[corr] as f64 } else { row.wtsp[i] as f64 }
        }
        Column::Data | Column::Model => {
            let s = if row.sigmasp.is_empty() { row.sigma[corr] } else { row.sigmasp[i] } as f64;
            1.0 / (s * s)
        }
    };
    if w.is_finite() && w > 0.0 { w } else { 0.0 }
}

/// Sums for one (output channel, correlation) of a bin.
#[derive(Clone, Default)]
struct Acc {
    n: u32,
    /// Σ w·v and Σ w per visibility column (indexed by `Column as usize`).
    vis: [Complex<f64>; 3],
    vw: [f64; 3],
    /// Scalar averaging: Σ w·value and Σ w per plot axis (x, y, color).
    val: [f64; 3],
    valw: [f64; 3],
    /// Σ channel frequency (Hz).
    freq: f64,
    /// Σ WEIGHT_SPECTRUM (or WEIGHT) and Σ 1/SIGMA_SPECTRUM² (or 1/SIGMA²).
    wtsp: f64,
    isigsp2: f64,
}

/// Row-level information about a bin.
struct Meta {
    /// The bin's first (earliest) row; scan, field, antennas etc. come from it.
    row: usize,
    /// Lowest spw in the bin (several with avgspw).
    spw: usize,
    nrows: u32,
    time_sum: f64,
    tmin: f64,
    tmax: f64,
    interval_sum: f64,
    uvw: [f64; 3],
    all_flag_row: bool,
    /// Per correlation slot: Σ WEIGHT and Σ 1/SIGMA² over rows.
    wt: Vec<f64>,
    isig2: Vec<f64>,
    /// Time after which no more rows can join the bin.
    end: f64,
}

struct Bin {
    meta: Meta,
    /// Indexed by `out_chan * nslots + slot`. `flagged` is only filled when
    /// flagged samples are being plotted.
    unflagged: Vec<Acc>,
    flagged: Vec<Acc>,
}

#[derive(Hash, PartialEq, Eq)]
struct Key {
    a1: i32,
    a2: i32,
    f1: i32,
    f2: i32,
    spw: i32,
    scan: i32,
    field: i32,
    array: i32,
    tbin: i64,
}

/// One averaged sample, handed to the caller to evaluate plot axes.
pub struct AvgPoint<'a> {
    ms: &'a MsMeta,
    meta: &'a Meta,
    acc: &'a Acc,
    out_chan: usize,
    pub corr_type: i32,
    flagged: bool,
    scalar: bool,
    corr_slot: usize,
}

impl AvgPoint<'_> {
    pub fn row(&self) -> usize {
        self.meta.row
    }

    pub fn spw(&self) -> usize {
        self.meta.spw
    }

    pub fn time(&self) -> f64 {
        self.meta.time_sum / self.meta.nrows as f64
    }

    /// Value of plot axis `k` (0 = x, 1 = y, 2 = color), which is `axis` with `dc`.
    pub fn value(&self, k: usize, axis: Axis, dc: DataColumn) -> f64 {
        use Axis::*;
        let (ms, m, a) = (self.ms, self.meta, self.acc);
        let r = m.row;
        let nrows = m.nrows as f64;
        let uvw = [m.uvw[0] / nrows, m.uvw[1] / nrows, m.uvw[2] / nrows];
        let freq = a.freq / a.n as f64;
        let wavelengths = |meters: f64| meters * freq / C_M_PER_S;
        let uvdist = (uvw[0] * uvw[0] + uvw[1] * uvw[1]).sqrt();
        let means = || std::array::from_fn(|c| a.vis[c] / a.vw[c]);
        let vis = |f: fn(Complex<f64>) -> f64| {
            if self.scalar { a.val[k] / a.valw[k] } else { dc.eval_c64(&means(), f) }
        };
        match axis {
            Scan => ms.scan[r] as f64,
            Field => ms.field[r] as f64,
            Time => self.time(),
            Interval => m.tmax - m.tmin + m.interval_sum / nrows,
            Spw => m.spw as f64,
            Chan => self.out_chan as f64,
            Freq => freq / 1e9,
            Corr => self.corr_type as f64,
            Ant1 => ms.ant1[r] as f64,
            Ant2 => ms.ant2[r] as f64,
            Baseline => {
                let (n, a1, a2) = (ms.nant() as i64, ms.ant1[r] as i64, ms.ant2[r] as i64);
                ((n + 1) * a1 - a1 * (a1 + 1) / 2 + a2) as f64
            }
            Row => r as f64,
            Observation => ms.obs[r] as f64,
            Intent => ms.state[r] as f64,
            Feed1 => ms.feed1[r] as f64,
            Feed2 => ms.feed2[r] as f64,
            Amp => vis(|c| c.norm()),
            Phase => vis(|c| c.im.atan2(c.re).to_degrees()),
            Real => vis(|c| c.re),
            Imag => vis(|c| c.im),
            Wt => m.wt[self.corr_slot],
            WtAmp => m.wt[self.corr_slot] * dc.eval_c64(&means(), |c| c.norm()),
            WtSp => a.wtsp,
            Sigma => 1.0 / m.isig2[self.corr_slot].sqrt(),
            SigmaSp => 1.0 / a.isigsp2.sqrt(),
            Flag => self.flagged as u8 as f64,
            FlagRow => m.all_flag_row as u8 as f64,
            UvDist => uvdist,
            UvWave => wavelengths(uvdist),
            U => uvw[0],
            V => uvw[1],
            W => uvw[2],
            UWave => wavelengths(uvw[0]),
            VWave => wavelengths(uvw[1]),
            WWave => wavelengths(uvw[2]),
        }
    }
}

/// Average the selected samples and call `emit` for each averaged sample.
/// `axes` are the plot axes (x, y and optionally color) with their data columns.
#[allow(clippy::too_many_arguments)]
pub(crate) fn for_each_averaged(
    reader: &mut RowReader,
    ms: &MsMeta,
    sel: &Selection,
    include_flagged: bool,
    progress: Option<&Progress>,
    avg: &Averaging,
    axes: &[(Axis, DataColumn)],
    mut emit: impl FnMut(&AvgPoint),
) -> Result<()> {
    // One slot per correlation type in the selection, so spws with different
    // polarization setups line up by type (RR with RR) under avgspw.
    let mut slot_of = [usize::MAX; 32];
    let mut slot_types = Vec::new();
    for dd in 0..ms.dd_spw.len() {
        let types = &ms.pol_corr_types[ms.dd_pol[dd] as usize];
        for &p in &sel.corrs[dd] {
            let t = types[p] as usize;
            if t < slot_of.len() && slot_of[t] == usize::MAX {
                slot_of[t] = slot_types.len();
                slot_types.push(types[p]);
            }
        }
    }
    let nslots = slot_types.len().max(1);
    // Whole bins of `avg.chan` channels; like mstransform, leftover channels
    // that don't fill a bin are dropped (unless the spw has fewer than one bin).
    let nout_of = |nchan: usize| (nchan / avg.chan).max(1);
    let nout = ms.spw_freqs.iter().map(|f| nout_of(f.len())).max().unwrap_or(1);

    let vis_cols: Vec<Column> = {
        let mut v = Vec::new();
        for &(a, d) in axes {
            for c in d.columns() {
                if a.uses_vis() && !v.contains(&c) {
                    v.push(c);
                }
            }
        }
        v
    };
    let need_wtsp = axes.iter().any(|(a, _)| *a == Axis::WtSp);
    let need_sigmasp = axes.iter().any(|(a, _)| *a == Axis::SigmaSp);

    // Rows in time order, so bins can be emitted once time passes their end.
    let mut rows: Vec<usize> =
        (0..ms.nrow).filter(|&r| sel.row_selected(ms, r) && (include_flagged || !ms.flag_row[r])).collect();
    rows.sort_by(|&a, &b| ms.time[a].total_cmp(&ms.time[b]));

    // Time bins, per scan/field chunk: like mstransform, a bin starts at the
    // first time not in the previous bin and takes times less than avgtime
    // after its start. (bin start, bin number) per chunk:
    let chunk = |r: usize| (if avg.scan { -1 } else { ms.scan[r] }, if avg.field { -1 } else { ms.field[r] });
    let mut chunk_bin: HashMap<(i32, i32), (f64, i64)> = HashMap::new();

    let mut bins: HashMap<Key, Bin> = HashMap::new();
    let mut row = RowData::default();
    let mut last_time = f64::NEG_INFINITY;
    let flush = |bins: &mut HashMap<Key, Bin>, upto: f64, emit: &mut dyn FnMut(&AvgPoint)| {
        bins.retain(|_, bin| {
            if bin.meta.end > upto {
                return true;
            }
            for j in 0..bin.unflagged.len() {
                let (acc, flagged) = match (&bin.unflagged[j], bin.flagged.get(j)) {
                    (u, _) if u.n > 0 => (u, false),
                    (_, Some(f)) if f.n > 0 => (f, true),
                    _ => continue,
                };
                let slot = j % nslots;
                emit(&AvgPoint {
                    ms,
                    meta: &bin.meta,
                    acc,
                    out_chan: j / nslots,
                    corr_type: slot_types.get(slot).copied().unwrap_or(0),
                    flagged,
                    scalar: avg.scalar,
                    corr_slot: slot,
                });
            }
            false
        });
    };

    for (n, &r) in rows.iter().enumerate() {
        if let Some(p) = progress
            && n.is_multiple_of(1024)
        {
            p.done.store(n * ms.nrow / rows.len(), Ordering::Relaxed);
        }
        let t = ms.time[r];
        if t > last_time {
            flush(&mut bins, t, &mut emit);
            last_time = t;
        }
        reader.read(r, &mut row)?;
        if !sel.uv_selected(ms, r, &row.uvw) {
            continue;
        }
        let dd = ms.ddid[r] as usize;
        let spw = ms.spw_of_row(r);
        let types = &ms.pol_corr_types[ms.pol_of_row(r)];
        row.r = r;
        row.spw = spw;
        row.ncorr = types.len();

        let (tbin, end) = if avg.time > 0.0 {
            let (start, k) = chunk_bin.entry(chunk(r)).or_insert((t, 0));
            if t - *start >= avg.time {
                (*start, *k) = (t, *k + 1);
            }
            (*k, *start + avg.time)
        } else {
            (t.to_bits() as i64, t)
        };
        let key = Key {
            a1: ms.ant1[r],
            a2: ms.ant2[r],
            f1: ms.feed1[r],
            f2: ms.feed2[r],
            spw: if avg.spw { -1 } else { spw as i32 },
            scan: if avg.scan { -1 } else { ms.scan[r] },
            field: if avg.field { -1 } else { ms.field[r] },
            array: ms.array[r],
            tbin,
        };
        let bin = bins.entry(key).or_insert_with(|| Bin {
            meta: Meta {
                row: r,
                spw,
                nrows: 0,
                time_sum: 0.0,
                tmin: t,
                tmax: t,
                interval_sum: 0.0,
                uvw: [0.0; 3],
                all_flag_row: true,
                wt: vec![0.0; nslots],
                isig2: vec![0.0; nslots],
                end,
            },
            unflagged: vec![Acc::default(); nout * nslots],
            flagged: if include_flagged { vec![Acc::default(); nout * nslots] } else { Vec::new() },
        });

        let m = &mut bin.meta;
        m.spw = m.spw.min(spw);
        m.nrows += 1;
        m.time_sum += t;
        m.tmin = m.tmin.min(t);
        m.tmax = m.tmax.max(t);
        m.interval_sum += ms.interval[r];
        (0..3).for_each(|i| m.uvw[i] += row.uvw[i]);
        m.all_flag_row &= ms.flag_row[r];
        for &p in &sel.corrs[dd] {
            let slot = slot_of[types[p] as usize];
            if !row.weight.is_empty() {
                m.wt[slot] += row.weight[p] as f64;
            }
            if !row.sigma.is_empty() {
                m.isig2[slot] += 1.0 / (row.sigma[p] as f64).powi(2);
            }
        }

        let nchan = ms.spw_freqs[spw].len();
        for &c in &sel.chans[dd] {
            let out_chan = if nchan >= avg.chan { c / avg.chan } else { 0 };
            if out_chan >= nout_of(nchan) {
                continue; // leftover channels past the last whole bin
            }
            let freq = ms.spw_freqs[spw][c];
            for &p in &sel.corrs[dd] {
                let i = c * row.ncorr + p;
                let is_flagged = row.flag[i] || ms.flag_row[r];
                if is_flagged && !include_flagged {
                    continue;
                }
                let j = out_chan * nslots + slot_of[types[p] as usize];
                let acc = if is_flagged { &mut bin.flagged[j] } else { &mut bin.unflagged[j] };
                acc.n += 1;
                acc.freq += freq;
                for &col in &vis_cols {
                    let w = weight(col, &row, i, p);
                    let v = row.vis[col as usize][i];
                    acc.vis[col as usize] += Complex::new(v.re as f64 * w, v.im as f64 * w);
                    acc.vw[col as usize] += w;
                }
                if avg.scalar {
                    for (k, &(axis, dc)) in axes.iter().enumerate() {
                        if axis.uses_vis() {
                            let w = weight(dc.columns()[0], &row, i, p);
                            acc.val[k] += w * value(axis, dc, ms, &row, c, p);
                            acc.valw[k] += w;
                        }
                    }
                }
                if need_wtsp {
                    acc.wtsp += if row.wtsp.is_empty() { row.weight[p] } else { row.wtsp[i] } as f64;
                }
                if need_sigmasp {
                    let s = if row.sigmasp.is_empty() { row.sigma[p] } else { row.sigmasp[i] } as f64;
                    acc.isigsp2 += 1.0 / (s * s);
                }
            }
        }
    }
    flush(&mut bins, f64::INFINITY, &mut emit);
    if let Some(p) = progress {
        p.done.store(ms.nrow, Ordering::Relaxed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_options() {
        assert!(Averaging::parse(&AvgArgs::default()).unwrap().is_none());
        let a = Averaging::parse(&AvgArgs { avgtime: "30s".into(), avgchannel: "4".into(), avgscan: true, ..Default::default() }).unwrap().unwrap();
        assert_eq!((a.time, a.chan, a.scan, a.field), (30.0, 4, true, false));
        // avgscan/avgfield only apply with avgtime.
        let a = Averaging::parse(&AvgArgs { avgchannel: "2".into(), avgscan: true, ..Default::default() }).unwrap().unwrap();
        assert!(!a.scan);
        assert!(Averaging::parse(&AvgArgs { avgchannel: "0".into(), ..Default::default() }).is_err());
        assert!(Averaging::parse(&AvgArgs { avgtime: "soon".into(), ..Default::default() }).is_err());
        let s = Averaging::parse(&AvgArgs { avgspw: true, scalar: true, ..Default::default() }).unwrap().unwrap();
        assert!(s.check_axis(Axis::Wt).is_err() && s.check_axis(Axis::Amp).is_ok());
    }
}
