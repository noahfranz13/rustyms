//! Binning in one pass when the plot ranges aren't known beforehand.
//!
//! Each reading thread bins a panel's samples into a fine grid. The first
//! samples are kept exactly and set the grid's starting range (unless the
//! range is known from the metadata). When a sample falls outside the grid,
//! the grid doubles its range on that side, merging cells in pairs. At the
//! end, the threads' grids are merged into the final view, cell by cell.

use crate::BinView;
use crate::color::{ColorBy, Grid};

/// Samples a panel's grid keeps exactly before it starts binning.
const SEED: usize = 4096;

type Range = (f64, f64);

/// One axis of a growing grid: it covers [lo, lo + span) in `n` cells.
#[derive(Clone, Copy, Debug)]
struct Extent {
    lo: f64,
    span: f64,
}

impl Extent {
    /// From a known range, or with room around the seed samples' range.
    fn new(known: Option<Range>, seen: Range) -> Self {
        if let Some((lo, hi)) = known
            && hi > lo
        {
            // A sliver past `hi` so it falls in the last cell, not outside.
            return Extent { lo, span: (hi - lo) * (1.0 + 1e-9) };
        }
        let (lo, hi) = seen;
        let span = if hi > lo { hi - lo } else { (lo.abs() * 1e-6).max(1e-9) };
        Extent { lo: lo - span / 2.0, span: span * 2.0 }
    }

    fn contains(&self, v: f64) -> bool {
        v >= self.lo && v < self.lo + self.span
    }

    /// Cell of `v` (which must be contained).
    fn cell(&self, v: f64, n: usize) -> usize {
        (((v - self.lo) / self.span * n as f64) as usize).min(n - 1)
    }

    /// Center of cell `i`.
    fn center(&self, i: usize, n: usize) -> f64 {
        self.lo + (i as f64 + 0.5) * self.span / n as f64
    }
}

/// One panel's samples as binned by one thread.
pub struct GrowGrid {
    n: usize,
    known: (Option<Range>, Option<Range>),
    /// The first samples (x, y, color value), kept exactly.
    seed: Vec<[f64; 3]>,
    /// Started once there are `SEED` samples. Column-major (cell = x * n +
    /// y), with y counting up from the low end: a row's samples share one or
    /// a few x values, so they land close together in memory.
    grid: Option<(Grid, Extent, Extent)>,
}

impl GrowGrid {
    /// A grid of `n` x `n` cells (`n` even), with axis ranges known in
    /// advance where given.
    pub fn new(n: usize, known: (Option<Range>, Option<Range>)) -> Self {
        GrowGrid { n: n.max(2) & !1, known, seed: Vec::new(), grid: None }
    }

    /// Add a sample; continuous color values are summed raw (see `Grid::add_raw`).
    pub fn add(&mut self, x: f64, y: f64, c: f64, color: &ColorBy, c0: f64) {
        let n = self.n;
        let Some((grid, ex, ey)) = &mut self.grid else {
            self.seed.push([x, y, c]);
            if self.seed.len() == SEED {
                let range = |i: usize| self.seed.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |r, s| (r.0.min(s[i]), r.1.max(s[i])));
                let (ex, ey) = (Extent::new(self.known.0, range(0)), Extent::new(self.known.1, range(1)));
                self.grid = Some((Grid::new(n, n, color.channels()), ex, ey));
            }
            return;
        };
        while !ex.contains(x) {
            grow(grid, ex, x, true);
        }
        while !ey.contains(y) {
            grow(grid, ey, y, false);
        }
        grid.add_raw(ex.cell(x, n) * n + ey.cell(y, n), c, color, c0);
    }

    /// Add these samples to `out`, which covers view `v`: the seed samples
    /// exactly, and each grid cell's samples at the cell's center.
    pub fn merge_into(&self, out: &mut Grid, v: BinView, color: &ColorBy, c0: f64) {
        for &[x, y, c] in &self.seed {
            if let Some(i) = v.pixel(x, y) {
                out.add_raw(i, c, color, c0);
            }
        }
        let Some((grid, ex, ey)) = &self.grid else { return };
        let (n, k) = (self.n, grid.k);
        for ix in 0..n {
            let xc = ex.center(ix, n);
            for iy in 0..n {
                let cell = ix * n + iy;
                let count = grid.counts[cell];
                if count == 0 {
                    continue;
                }
                if let Some(i) = v.pixel(xc, ey.center(iy, n)) {
                    out.counts[i] += count;
                    for j in 0..k {
                        out.sums[i * k + j] += grid.sums[cell * k + j];
                    }
                }
            }
        }
    }
}

/// Double an axis's range towards `v`, merging pairs of cells along it.
fn grow(grid: &mut Grid, e: &mut Extent, v: f64, along_x: bool) {
    let (n, k) = (grid.w, grid.k);
    let half = n / 2;
    // Old cells 2i and 2i+1 become new cell `offset + i`.
    let offset = if v < e.lo { half } else { 0 };
    // `a` counts along the axis being doubled, `b` along the other one.
    let index = |a: usize, b: usize| if along_x { a * n + b } else { b * n + a };
    let mut counts = vec![0u32; n * n];
    let mut sums = vec![0f32; n * n * k];
    for b in 0..n {
        for a in 0..n {
            let (from, to) = (index(a, b), index(offset + a / 2, b));
            counts[to] += grid.counts[from];
            for j in 0..k {
                sums[to * k + j] += grid.sums[from * k + j];
            }
        }
    }
    grid.counts = counts;
    grid.sums = sums;
    if v < e.lo {
        e.lo -= e.span;
    }
    e.span *= 2.0;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Growing keeps every sample, near its true position.
    #[test]
    fn grows_and_merges() {
        let color = ColorBy::Density;
        let mut g = GrowGrid::new(64, (None, None));
        let mut pts = Vec::new();
        for i in 0..20_000 {
            // A tight cloud first, then far outliers on both sides.
            let (x, y) = if i < 10_000 {
                (0.37 + (i % 100) as f64 / 100.0, 0.37 + (i / 100) as f64 / 100.0)
            } else {
                ((i % 7) as f64 * 30.0 - 86.7, (i % 11) as f64 * 9.0 - 42.8)
            };
            g.add(x, y, 0.0, &color, 0.0);
            pts.push((x, y));
        }
        let v = BinView { x: (-100.0, 100.0), y: (-50.0, 50.0), w: 20, h: 10 };
        let mut out = Grid::new(20, 10, 0);
        g.merge_into(&mut out, v, &color, 0.0);
        let mut exact = Grid::new(20, 10, 0);
        for &(x, y) in &pts {
            exact.add(v.pixel(x, y).unwrap(), 0.0, &color);
        }
        assert_eq!(out.counts.iter().sum::<u32>(), 20_000);
        // Cells are much smaller than these pixels, so almost nothing moves.
        let moved: u32 = out.counts.iter().zip(&exact.counts).map(|(a, b)| a.abs_diff(*b)).sum();
        assert!(moved < 200, "{moved} samples moved");
    }
}
