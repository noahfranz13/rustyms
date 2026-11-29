//! Reading the main table in blocks of consecutive rows (one casacore call
//! per column per block), and processing the blocks in parallel.

use crate::Progress;
use crate::average::Averaging;
use crate::axis::{Axis, RowData};
use crate::blockread::{BlockTable, Element};
use crate::datacol::{Column, DataColumn};
use crate::ms::MsMeta;
use crate::select::Selection;
use anyhow::{Context, Result, bail};
use rubbl_casatables::{CasaScalarData, Complex, Table, TableOpenMode};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use rayon::prelude::*;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

/// Rows per block: a few MB of visibilities, a few casacore tiles high.
const BLOCK_ROWS: usize = 2048;

/// How many rows ahead of the reader to ask the kernel to read in.
const PREFETCH_ROWS: usize = 64 * 1024;

/// Consecutive rows whose cells all have the same shape (`ncorr` x `nchan`).
/// Columns that aren't needed are left empty.
#[derive(Default)]
pub(crate) struct Block {
    pub r0: usize,
    pub n: usize,
    ncorr: usize,
    ncell: usize,
    vis: [Vec<Complex<f32>>; 3],
    flag: Vec<bool>,
    weight: Vec<f32>,
    sigma: Vec<f32>,
    wtsp: Vec<f32>,
    sigmasp: Vec<f32>,
    uvw: Vec<f64>,
}

impl Block {
    pub fn rows(&self) -> std::ops::Range<usize> {
        self.r0..self.r0 + self.n
    }

    /// Copy row `r`'s cells into `row` and set `row.r`.
    pub fn copy_row(&self, r: usize, row: &mut RowData) {
        fn copy<T: Copy>(dst: &mut Vec<T>, src: &[T], k: usize, n: usize) {
            dst.clear();
            if !src.is_empty() {
                dst.extend_from_slice(&src[k * n..(k + 1) * n]);
            }
        }
        let (k, nc, np) = (r - self.r0, self.ncell, self.ncorr);
        for (dst, src) in row.vis.iter_mut().zip(&self.vis) {
            copy(dst, src, k, nc);
        }
        copy(&mut row.flag, &self.flag, k, nc);
        copy(&mut row.weight, &self.weight, k, np);
        copy(&mut row.sigma, &self.sigma, k, np);
        copy(&mut row.wtsp, &self.wtsp, k, nc);
        copy(&mut row.sigmasp, &self.sigmasp, k, nc);
        if !self.uvw.is_empty() {
            row.uvw = [self.uvw[3 * k], self.uvw[3 * k + 1], self.uvw[3 * k + 2]];
        }
        row.r = r;
    }
}

/// Reads the per-row cells the plot needs.
pub(crate) struct RowReader {
    /// For rows a block read can't handle (cells of unexpected shape).
    table: Table,
    blocks: BlockTable,
    vis: Vec<Column>,
    weight: bool,
    sigma: bool,
    wtsp: bool,
    sigmasp: bool,
    uvw: bool,
    /// Data files of the big columns read, and their sizes, for prefetching.
    files: Vec<(CString, u64)>,
    path: PathBuf,
    /// The cached cells this reader reads from instead of the MS (see `RowCache`).
    cache: Option<Arc<RowCache>>,
    /// A cache being filled with the blocks this reader reads.
    building: Option<RowCache>,
}

impl RowReader {
    pub fn new(
        path: &std::path::Path,
        ms: &MsMeta,
        axes: &[(Axis, DataColumn)],
        sel: &Selection,
        avg: Option<&Averaging>,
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
        // Averaging weights: WEIGHT(_SPECTRUM) for corrected data, SIGMA(_SPECTRUM) otherwise.
        let avg_corrected = avg.is_some() && vis.contains(&Column::Corrected);
        let avg_raw = avg.is_some() && vis.iter().any(|&c| c != Column::Corrected);
        let mut blocks = BlockTable::open(path)?;
        let mut big: Vec<&str> = vis.iter().map(|c| c.ms_name()).collect();
        big.push("FLAG");
        if has_wtsp && (uses(Axis::WtSp) || avg_corrected) {
            big.push("WEIGHT_SPECTRUM");
        }
        if has_sigmasp && (uses(Axis::SigmaSp) || avg_raw) {
            big.push("SIGMA_SPECTRUM");
        }
        let files = big.iter().flat_map(|c| tile_file(path, &mut blocks, c)).collect();
        Ok(RowReader {
            table: Table::open(path, TableOpenMode::Read)?,
            blocks,
            files,
            path: path.to_path_buf(),
            cache: None,
            building: None,
            weight: uses(Axis::Wt) || uses(Axis::WtAmp) || (uses(Axis::WtSp) && !has_wtsp) || avg_corrected,
            sigma: uses(Axis::Sigma) || (uses(Axis::SigmaSp) && !has_sigmasp) || avg_raw,
            wtsp: has_wtsp && (uses(Axis::WtSp) || avg_corrected),
            sigmasp: has_sigmasp && (uses(Axis::SigmaSp) || avg_raw),
            vis,
            uvw: axes.iter().any(|&(a, _)| a.uses_uvw()) || sel.needs_uvw(),
        })
    }

    /// The whole UVW column.
    pub fn uvw_column(&mut self, ms: &MsMeta) -> Result<Vec<[f64; 3]>> {
        const ROWS: usize = 1 << 16;
        let mut out = Vec::with_capacity(ms.nrow);
        let mut buf = Vec::new();
        for r0 in (0..ms.nrow).step_by(ROWS) {
            let n = ROWS.min(ms.nrow - r0);
            if self.column("UVW", &[3], r0, n, &mut buf, false).is_err() {
                self.column("UVW", &[3], r0, n, &mut buf, true)?;
            }
            out.extend(buf.chunks_exact(3).map(|c| [c[0], c[1], c[2]]));
        }
        Ok(out)
    }

    /// Fill `b` with the rows from `r0` (which must be wanted) up to the
    /// first row that isn't wanted or has a different cell shape.
    pub fn read_block(&mut self, ms: &MsMeta, r0: usize, want: &dyn Fn(usize) -> bool, b: &mut Block) -> Result<()> {
        let shape = |r: usize| {
            let dd = ms.ddid[r] as usize;
            (ms.pol_corr_types[ms.dd_pol[dd] as usize].len(), ms.spw_freqs[ms.dd_spw[dd] as usize].len())
        };
        let (ncorr, nchan) = shape(r0);
        let mut n = 1;
        while n < BLOCK_ROWS
            && r0 + n < ms.nrow
            && want(r0 + n)
            && (ms.ddid[r0 + n] == ms.ddid[r0] || shape(r0 + n) == (ncorr, nchan))
        {
            n += 1;
        }
        b.r0 = r0;
        b.n = n;
        b.ncorr = ncorr;
        b.ncell = ncorr * nchan;
        if let Some(cache) = &self.cache {
            self.fill_from_cache(b, &cache.clone());
        } else if self.fill(b, nchan, false).is_err() {
            // e.g. a column whose cells don't match the spectral setup: one row at a time.
            self.fill(b, nchan, true)
                .with_context(|| format!("reading rows {r0}..{} of {}", r0 + n, self.table.file_name().unwrap_or_default()))?;
        }
        Ok(())
    }

    /// Fill `b`'s rows from the cache (which holds all of them).
    fn fill_from_cache(&self, b: &mut Block, c: &RowCache) {
        fn copy<T: Copy>(out: &mut Vec<T>, src: &[T], starts: &[usize], rows: &[u32], n: usize) {
            out.clear();
            for &i in rows {
                let s = starts[i as usize];
                out.extend_from_slice(&src[s..s + n]);
            }
        }
        let rows = &c.index[b.r0..b.r0 + b.n];
        let (nc, np) = (b.ncell, b.ncorr);
        for (i, v) in b.vis.iter_mut().enumerate() {
            match self.vis.iter().any(|col| *col as usize == i) {
                true => copy(v, &c.vis[i], &c.cell_start, rows, nc),
                false => v.clear(),
            }
        }
        copy(&mut b.flag, &c.flag, &c.cell_start, rows, nc);
        let opt = [
            (self.weight, &mut b.weight, &c.weight, &c.corr_start, np),
            (self.sigma, &mut b.sigma, &c.sigma, &c.corr_start, np),
            (self.wtsp, &mut b.wtsp, &c.wtsp_data, &c.cell_start, nc),
            (self.sigmasp, &mut b.sigmasp, &c.sigmasp_data, &c.cell_start, nc),
        ];
        for (needed, out, src, starts, n) in opt {
            if needed { copy(out, src, starts, rows, n) } else { out.clear() }
        }
        b.uvw.clear();
        if self.uvw {
            b.uvw.extend(rows.iter().flat_map(|&i| c.uvw[3 * i as usize..3 * i as usize + 3].iter().copied()));
        }
    }

    /// Read from the GUI's row cache from now on if it holds every row
    /// `want`s and every column this reader needs. Returns whether it does.
    pub fn use_cache(&mut self, ms: &MsMeta, want: &(dyn Fn(usize) -> bool + Sync)) -> bool {
        if self.building.is_some() {
            return false;
        }
        let cache = ROW_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.cache = cache.filter(|c| {
            c.path == self.path
                && crate::ms::fingerprint(&self.path) == Some(c.fingerprint)
                && c.index.len() == ms.nrow
                && self.vis.iter().all(|v| c.vis_cols.contains(v))
                && (!self.wtsp || c.wtsp)
                && (!self.sigmasp || c.sigmasp)
                && (0..ms.nrow).into_par_iter().all(|r| !want(r) || c.index[r] != u32::MAX)
        });
        self.cache.is_some()
    }

    /// Bytes a cache of the rows `want`s, with the columns this reader needs, would take.
    pub fn cache_bytes(&self, ms: &MsMeta, want: &(dyn Fn(usize) -> bool + Sync)) -> usize {
        let per_cell = 8 * self.vis.len() + 1 + 4 * (self.wtsp as usize + self.sigmasp as usize);
        let per_ddid: Vec<usize> = (0..ms.dd_spw.len())
            .map(|dd| {
                let ncorr = ms.pol_corr_types[ms.dd_pol[dd] as usize].len();
                ncorr * ms.spw_freqs[ms.dd_spw[dd] as usize].len() * per_cell + 8 * ncorr + 24 + 16
            })
            .collect();
        4 * ms.nrow + (0..ms.nrow).into_par_iter().filter(|&r| want(r)).map(|r| per_ddid[ms.ddid[r] as usize]).sum::<usize>()
    }

    /// Start keeping the blocks read from now on in a new row cache (also
    /// reading the small columns it always holds).
    pub fn start_cache(&mut self, ms: &MsMeta) {
        let Some(fingerprint) = crate::ms::fingerprint(&self.path) else { return };
        (self.weight, self.sigma, self.uvw) = (true, true, true);
        self.building = Some(RowCache {
            path: self.path.clone(),
            fingerprint,
            vis_cols: self.vis.clone(),
            wtsp: self.wtsp,
            sigmasp: self.sigmasp,
            index: vec![u32::MAX; ms.nrow],
            ..Default::default()
        });
    }

    /// Make the cache being built the GUI's row cache (when the pass that
    /// filled it read every wanted row), or drop it.
    pub fn finish_cache(&mut self, complete: bool) {
        if let Some(c) = self.building.take()
            && complete
        {
            *ROW_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(c));
        }
    }

    fn fill(&mut self, b: &mut Block, nchan: usize, per_row: bool) -> Result<()> {
        let (r0, n, ncorr) = (b.r0, b.n, b.ncorr);
        let cell = [ncorr as u64, nchan as u64];
        let mut vis = std::mem::take(&mut b.vis);
        for (i, v) in vis.iter_mut().enumerate() {
            match self.vis.iter().find(|c| **c as usize == i) {
                Some(c) => self.column(c.ms_name(), &cell, r0, n, v, per_row)?,
                None => v.clear(),
            }
        }
        b.vis = vis;
        self.column("FLAG", &cell, r0, n, &mut b.flag, per_row)?;
        let opt = [
            (self.weight, "WEIGHT", &mut b.weight, &cell[..1]),
            (self.sigma, "SIGMA", &mut b.sigma, &cell[..1]),
            (self.wtsp, "WEIGHT_SPECTRUM", &mut b.wtsp, &cell[..]),
            (self.sigmasp, "SIGMA_SPECTRUM", &mut b.sigmasp, &cell[..]),
        ];
        for (needed, name, buf, dims) in opt {
            if needed { self.column(name, dims, r0, n, buf, per_row)? } else { buf.clear() }
        }
        if self.uvw { self.column("UVW", &[3], r0, n, &mut b.uvw, per_row)? } else { b.uvw.clear() }
        Ok(())
    }

    /// Read `n` rows of an array column whose cells have shape `dims` into `out`.
    fn column<T: Element + CasaScalarData + Default>(
        &mut self,
        name: &str,
        dims: &[u64],
        r0: usize,
        n: usize,
        out: &mut Vec<T>,
        per_row: bool,
    ) -> Result<()> {
        let cell = dims.iter().product::<u64>() as usize;
        out.resize(cell * n, T::default());
        if !per_row {
            return self.blocks.read(&CString::new(name)?, dims, r0 as u64, n as u64, out);
        }
        for k in 0..n {
            let v: Vec<T> = self.table.get_cell_as_vec(name, (r0 + k) as u64)?;
            if v.len() != cell {
                bail!("{name} in row {} has {} values, expected {cell}", r0 + k, v.len());
            }
            out[k * cell..(k + 1) * cell].copy_from_slice(&v);
        }
        Ok(())
    }
}

/// Ask the kernel to read in the data of the wanted rows up to
/// `PREFETCH_ROWS` past the reader's position `pos`, until `done`, so the
/// reader doesn't wait on the disk. Runs on its own thread because the
/// kernel can block while queueing the reads. Assumes rows are stored in
/// order, as with a single hypercube per column (see `tile_file`).
fn prefetch(files: &[(CString, u64)], ms: &MsMeta, want: &(dyn Fn(usize) -> bool + Sync), pos: &AtomicUsize, done: &AtomicBool) {
    let mut next = 0; // rows before this are dealt with
    while !done.load(Ordering::Relaxed) && next < ms.nrow {
        let r = pos.load(Ordering::Relaxed);
        next = next.max(r);
        let end = (r + PREFETCH_ROWS).min(ms.nrow);
        if next + BLOCK_ROWS > end && end < ms.nrow {
            std::thread::sleep(std::time::Duration::from_millis(1));
            continue;
        }
        let mut a = next;
        while a < end && !want(a) {
            a += 1;
        }
        let mut b = a;
        while b < end && b - a < 8 * BLOCK_ROWS && want(b) {
            b += 1;
        }
        if b > a {
            for (path, size) in files {
                // A little extra on each side for tile boundaries and file headers.
                let per_row = *size as f64 / ms.nrow as f64;
                let lo = ((a as f64 - 512.0) * per_row).max(0.0) as u64;
                let hi = ((b as f64 + 512.0) * per_row) as u64;
                crate::blockread::willneed(path, lo, hi - lo);
            }
        }
        next = b.max(a);
    }
}

/// The file holding column `col`'s tiles, if it's a tiled column with a
/// single data file (one hypercube, so rows are stored in order).
fn tile_file(path: &std::path::Path, blocks: &mut BlockTable, col: &str) -> Option<(CString, u64)> {
    let seqnr = blocks.column_seqnr(&CString::new(col).ok()?)?;
    let prefix = format!("table.f{seqnr}_TSM");
    let mut found = std::fs::read_dir(path).ok()?.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&prefix));
    let file = found.next()?;
    if found.next().is_some() {
        return None;
    }
    let size = file.metadata().ok()?.len();
    Some((CString::new(file.path().to_string_lossy().as_bytes()).ok()?, size))
}

/// The raw cells of an MS's selected rows, kept in memory by the GUI (only
/// when they fit alongside the plotted samples), so another plot of the same
/// rows and columns reads memory instead of the disk. FLAG, WEIGHT, SIGMA
/// and UVW are always kept; visibility and spectral weight columns are those
/// the plot that built it needed.
#[derive(Default)]
pub(crate) struct RowCache {
    path: PathBuf,
    fingerprint: crate::ms::Fingerprint,
    vis_cols: Vec<Column>,
    wtsp: bool,
    sigmasp: bool,
    /// Per MS row: its position among the cached rows, or u32::MAX.
    index: Vec<u32>,
    /// Per cached row: where its cells, and its per-correlation values, start.
    cell_start: Vec<usize>,
    corr_start: Vec<usize>,
    vis: [Vec<Complex<f32>>; 3],
    flag: Vec<bool>,
    weight: Vec<f32>,
    sigma: Vec<f32>,
    wtsp_data: Vec<f32>,
    sigmasp_data: Vec<f32>,
    uvw: Vec<f64>,
}

impl RowCache {
    /// Add a block read from the MS.
    fn append(&mut self, b: &Block) {
        let (nc, np) = (b.ncell, b.ncorr);
        for k in 0..b.n {
            if self.index[b.r0 + k] != u32::MAX {
                continue;
            }
            self.index[b.r0 + k] = self.cell_start.len() as u32;
            self.cell_start.push(self.flag.len());
            self.corr_start.push(self.weight.len());
            for c in &self.vis_cols {
                let i = *c as usize;
                self.vis[i].extend_from_slice(&b.vis[i][k * nc..(k + 1) * nc]);
            }
            self.flag.extend_from_slice(&b.flag[k * nc..(k + 1) * nc]);
            self.weight.extend_from_slice(&b.weight[k * np..(k + 1) * np]);
            self.sigma.extend_from_slice(&b.sigma[k * np..(k + 1) * np]);
            if self.wtsp {
                self.wtsp_data.extend_from_slice(&b.wtsp[k * nc..(k + 1) * nc]);
            }
            if self.sigmasp {
                self.sigmasp_data.extend_from_slice(&b.sigmasp[k * nc..(k + 1) * nc]);
            }
            self.uvw.extend_from_slice(&b.uvw[3 * k..3 * k + 3]);
        }
    }

    fn bytes(&self) -> usize {
        4 * self.index.len()
            + 16 * self.cell_start.len()
            + self.vis.iter().map(|v| 8 * v.len()).sum::<usize>()
            + self.flag.len()
            + 4 * (self.weight.len() + self.sigma.len() + self.wtsp_data.len() + self.sigmasp_data.len())
            + 8 * self.uvw.len()
    }
}

/// The GUI's row cache (see `RowCache`), when it's on.
static ROW_CACHE: Mutex<Option<Arc<RowCache>>> = Mutex::new(None);
static ROW_CACHE_ON: AtomicBool = AtomicBool::new(false);

/// Turn on the row cache (the GUI does; one-off plots gain nothing from it).
pub fn enable_row_cache() {
    ROW_CACHE_ON.store(true, Ordering::Relaxed);
}

pub(crate) fn row_cache_on() -> bool {
    ROW_CACHE_ON.load(Ordering::Relaxed)
}

/// Free the row cache.
pub(crate) fn drop_row_cache() {
    *ROW_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Size of the row cache in bytes (0 without one).
pub(crate) fn row_cache_bytes() -> usize {
    ROW_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |c| c.bytes())
}

/// Returned (as an error) when `stop` asked a pass to end early.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// Read every wanted row in blocks on this thread and hand the blocks to
/// worker threads, each with its own state from `init`: each block to one
/// worker, or with `broadcast` to all of them (which then share out its rows
/// themselves). `process(state, worker, nworkers, block)` handles a block.
/// Returns the workers' states. casacore isn't thread-safe, so only this
/// thread reads.
#[allow(clippy::too_many_arguments)]
pub(crate) fn par_blocks<W: Send>(
    reader: &mut RowReader,
    ms: &MsMeta,
    want: &(dyn Fn(usize) -> bool + Sync),
    progress: Option<&Progress>,
    stop: Option<&(dyn Fn() -> bool + Sync)>,
    broadcast: bool,
    init: impl Fn() -> W + Sync,
    process: impl Fn(&mut W, usize, usize, &Block) + Sync,
) -> Result<Vec<W>> {
    // Broadcast workers each look at every row, so beyond a few they mostly
    // add overhead (and, on laptops, heat that slows the reading thread).
    let most = if broadcast { 4 } else { usize::MAX };
    let nworkers = rayon::current_num_threads().saturating_sub(1).clamp(1, most);
    let queues = if broadcast { nworkers } else { 1 };
    let (txs, rxs): (Vec<_>, Vec<_>) = (0..queues).map(|_| mpsc::sync_channel::<Arc<Block>>(2 * nworkers)).unzip();
    let rxs: Vec<Mutex<mpsc::Receiver<Arc<Block>>>> = rxs.into_iter().map(Mutex::new).collect();
    // Used blocks come back for reuse, so their buffers aren't reallocated.
    let (free_tx, free_rx) = mpsc::channel::<Arc<Block>>();
    let (pos, done) = (AtomicUsize::new(0), AtomicBool::new(false));
    if row_cache_on() {
        reader.use_cache(ms, want);
    }
    let files = if reader.cache.is_some() { Vec::new() } else { std::mem::take(&mut reader.files) };
    let result = std::thread::scope(|s| {
        if !files.is_empty() {
            s.spawn(|| prefetch(&files, ms, want, &pos, &done));
        }
        let workers: Vec<_> = (0..nworkers)
            .map(|w| {
                let (rx, free_tx, init, process) = (&rxs[w % queues], free_tx.clone(), &init, &process);
                s.spawn(move || {
                    let mut state = init();
                    loop {
                        let next = rx.lock().unwrap().recv();
                        let Ok(b) = next else { break };
                        process(&mut state, w, nworkers, &b);
                        let _ = free_tx.send(b);
                    }
                    state
                })
            })
            .collect();
        let mut spare: Vec<Block> = Vec::new();
        let read = (|| -> Result<()> {
            let mut r = 0;
            while r < ms.nrow {
                if !want(r) {
                    r += 1;
                    continue;
                }
                if stop.is_some_and(|f| f()) {
                    return Err(Cancelled.into());
                }
                if let Some(p) = progress {
                    p.done.store(r, Ordering::Relaxed);
                }
                pos.store(r, Ordering::Relaxed);
                // The last worker done with a block hands back the only reference.
                spare.extend(free_rx.try_iter().filter_map(|b| Arc::try_unwrap(b).ok()));
                let mut b = spare.pop().unwrap_or_default();
                reader.read_block(ms, r, want, &mut b)?;
                if let Some(c) = &mut reader.building {
                    c.append(&b);
                }
                r = b.r0 + b.n;
                let b = Arc::new(b);
                for tx in &txs {
                    if tx.send(b.clone()).is_err() {
                        bail!("a worker thread stopped");
                    }
                }
            }
            Ok(())
        })();
        drop(txs);
        done.store(true, Ordering::Relaxed);
        let states: Vec<W> = workers.into_iter().map(|w| w.join().expect("worker thread panicked")).collect();
        if let Some(p) = progress {
            p.done.store(ms.nrow, Ordering::Relaxed);
        }
        read.map(|_| states)
    });
    if !files.is_empty() {
        reader.files = files;
    }
    result
}
