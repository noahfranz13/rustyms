//! Coloring binned pixels: by density (the default) or by a third axis.

use crate::axis::Axis;
use plotters::style::colors::colormaps::ViridisRGB;
use rayon::prelude::*;
use std::sync::OnceLock;

/// Category colors (matplotlib's tab10), reused cyclically.
pub const PALETTE: [[u8; 3]; 10] = [
    [31, 119, 180],
    [255, 127, 14],
    [44, 160, 44],
    [214, 39, 40],
    [148, 103, 189],
    [140, 86, 75],
    [227, 119, 194],
    [127, 127, 127],
    [188, 189, 34],
    [23, 190, 207],
];

/// Palette slot of category value `v`, given the smallest category value.
pub fn palette_slot(v: i64, min: i64) -> usize {
    (v - min).rem_euclid(PALETTE.len() as i64) as usize
}

/// How pixels are colored.
#[derive(Clone, Debug)]
pub enum ColorBy {
    /// log(number of samples), on the viridis colormap.
    Density,
    /// Mean value of `axis` over the pixel's samples, on the viridis colormap
    /// spanning `range`.
    Continuous { axis: Axis, label: String, range: (f64, f64) },
    /// Count-weighted blend of the category colors of the pixel's samples.
    /// `values` are the categories present (sorted) with their legend labels;
    /// value v gets `PALETTE[(v - values[0]) mod 10]`.
    Categorical { axis: Axis, label: String, values: Vec<(i64, String)> },
}

impl ColorBy {
    pub fn axis(&self) -> Option<Axis> {
        match self {
            ColorBy::Density => None,
            ColorBy::Continuous { axis, .. } | ColorBy::Categorical { axis, .. } => Some(*axis),
        }
    }

    /// Floats accumulated per pixel besides the count.
    pub fn channels(&self) -> usize {
        match self {
            ColorBy::Density => 0,
            ColorBy::Continuous { .. } => 1,
            ColorBy::Categorical { .. } => 3,
        }
    }

    pub fn category_color(&self, v: i64) -> [u8; 3] {
        match self {
            ColorBy::Categorical { values, .. } if !values.is_empty() => PALETTE[palette_slot(v, values[0].0)],
            _ => PALETTE[0],
        }
    }

    /// Add one sample's color-axis value to a pixel's sums.
    #[inline]
    fn add(&self, c: f64, sums: &mut [f32]) {
        match self {
            ColorBy::Density => {}
            ColorBy::Continuous { range, .. } => {
                let t = if range.1 > range.0 { (c - range.0) / (range.1 - range.0) } else { 0.5 };
                sums[0] += t.clamp(0.0, 1.0) as f32;
            }
            ColorBy::Categorical { .. } => {
                let col = self.category_color(c.round() as i64);
                sums.iter_mut().zip(col).for_each(|(s, v)| *s += v as f32);
            }
        }
    }

    /// Final RGBA pixels; empty pixels are transparent. With a color axis,
    /// sparse pixels are drawn fainter so the density stays visible.
    pub fn rgba(&self, g: &Grid) -> Vec<[u8; 4]> {
        let lut = viridis_lut();
        let lmax = (*g.counts.par_iter().max().unwrap_or(&1) as f64).ln_1p();
        let k = g.k;
        (0..g.counts.len())
            .into_par_iter()
            .map(|i| {
                let n = g.counts[i];
                if n == 0 {
                    return [0, 0, 0, 0];
                }
                let density = (n as f64).ln_1p() / lmax;
                let alpha = (255.0 * (0.6 + 0.4 * density)) as u8;
                let s = &g.sums[i * k..i * k + k];
                match self {
                    ColorBy::Density => lut[(density * 255.0).round() as usize],
                    ColorBy::Continuous { .. } => {
                        let [r, gr, b, _] = lut[((s[0] / n as f32) * 255.0).round().clamp(0.0, 255.0) as usize];
                        [r, gr, b, alpha]
                    }
                    ColorBy::Categorical { .. } => {
                        let c = |j: usize| (s[j] / n as f32).round() as u8;
                        [c(0), c(1), c(2), alpha]
                    }
                }
            })
            .collect()
    }
}

/// The 256-entry viridis colormap (interpolating it per pixel is slow).
pub fn viridis_lut() -> &'static [[u8; 4]; 256] {
    static LUT: OnceLock<[[u8; 4]; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let c = ViridisRGB::get_color_normalized(i as f64, 0.0, 255.0);
            [c.0, c.1, c.2, 255]
        })
    })
}

/// Per-pixel sample counts plus `k` color sums per pixel, row-major
/// (row 0 at the top) unless noted.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub w: usize,
    pub h: usize,
    pub k: usize,
    pub counts: Vec<u32>,
    pub sums: Vec<f32>,
}

impl Grid {
    pub fn new(w: usize, h: usize, k: usize) -> Self {
        Grid { w, h, k, counts: vec![0; w * h], sums: vec![0.0; w * h * k] }
    }

    #[inline]
    pub fn add(&mut self, i: usize, c: f64, color: &ColorBy) {
        self.counts[i] += 1;
        if self.k > 0 {
            color.add(c, &mut self.sums[i * self.k..(i + 1) * self.k]);
        }
    }

    /// Like `add`, for passes that bin before the color-axis range is known:
    /// a continuous color value is summed as `c - c0`, and `normalize` turns
    /// the sums into colormap positions once the range is known.
    #[inline]
    pub fn add_raw(&mut self, i: usize, c: f64, color: &ColorBy, c0: f64) {
        self.counts[i] += 1;
        match color {
            ColorBy::Density => {}
            ColorBy::Continuous { .. } => self.sums[i] += (c - c0) as f32,
            ColorBy::Categorical { .. } => color.add(c, &mut self.sums[i * 3..i * 3 + 3]),
        }
    }

    /// Turn continuous sums from `add_raw` into the sums `add` would have made.
    pub fn normalize(&mut self, color: &ColorBy, c0: f64) {
        if let ColorBy::Continuous { range, .. } = color {
            let span = range.1 - range.0;
            self.sums.par_iter_mut().zip(&self.counts).for_each(|(s, &n)| {
                let n = n as f64;
                *s = if span > 0.0 { ((*s as f64 - n * (range.0 - c0)) / span).clamp(0.0, n) as f32 } else { (0.5 * n) as f32 };
            });
        }
    }

    /// Sum several grids of the same shape, in parallel over pixel blocks.
    pub fn sum(grids: &[Grid], w: usize, h: usize, k: usize) -> Grid {
        const BLOCK: usize = 1 << 14;
        let mut out = Grid::new(w, h, k);
        out.counts.par_chunks_mut(BLOCK).enumerate().for_each(|(b, dst)| {
            for g in grids {
                dst.iter_mut().zip(&g.counts[b * BLOCK..]).for_each(|(a, v)| *a += v);
            }
        });
        if k > 0 {
            out.sums.par_chunks_mut(BLOCK * k).enumerate().for_each(|(b, dst)| {
                for g in grids {
                    dst.iter_mut().zip(&g.sums[b * BLOCK * k..]).for_each(|(a, v)| *a += v);
                }
            });
        }
        out
    }

    /// Convert from column-major (index = x * h + y) to row-major.
    pub fn from_col_major(self) -> Grid {
        let (w, h, k) = (self.w, self.h, self.k);
        let mut out = Grid::new(w, h, k);
        out.counts.par_chunks_mut(w.max(1)).enumerate().for_each(|(y, row)| {
            for (x, v) in row.iter_mut().enumerate() {
                *v = self.counts[x * h + y];
            }
        });
        if k > 0 {
            out.sums.par_chunks_mut((w * k).max(1)).enumerate().for_each(|(y, row)| {
                for x in 0..w {
                    row[x * k..(x + 1) * k].copy_from_slice(&self.sums[(x * h + y) * k..(x * h + y + 1) * k]);
                }
            });
        }
        out
    }

    /// Widen points by up to ±kx columns and ±ky rows (display only): each
    /// pixel takes the contents of the busiest pixel in its window.
    pub fn dilate(&mut self, kx: usize, ky: usize) {
        let (w, h) = (self.w, self.h);
        for (axis_len, k_win, horizontal) in [(w, kx, true), (h, ky, false)] {
            if k_win == 0 {
                continue;
            }
            let src = self.clone();
            for y in 0..h {
                for x in 0..w {
                    let pos = if horizontal { x } else { y };
                    let range = pos.saturating_sub(k_win)..(pos + k_win + 1).min(axis_len);
                    let best = range
                        .map(|p| if horizontal { y * w + p } else { p * w + x })
                        .max_by_key(|&j| src.counts[j])
                        .unwrap();
                    let i = y * w + x;
                    self.counts[i] = src.counts[best];
                    let k = self.k;
                    self.sums[i * k..(i + 1) * k].copy_from_slice(&src.sums[best * k..(best + 1) * k]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categorical_blend_and_continuous_mean() {
        let cat = ColorBy::Categorical { axis: Axis::Scan, label: "Scan".into(), values: vec![(1, "1".into()), (2, "2".into())] };
        let mut g = Grid::new(2, 1, cat.channels());
        g.add(0, 1.0, &cat); // palette 0
        g.add(0, 2.0, &cat); // palette 1
        g.add(1, 2.0, &cat);
        let px = cat.rgba(&g);
        let mid = |j: usize| ((PALETTE[0][j] as f32 + PALETTE[1][j] as f32) / 2.0).round() as u8;
        assert_eq!(&px[0][..3], &[mid(0), mid(1), mid(2)]);
        assert_eq!(&px[1][..3], &PALETTE[1]);
        assert_eq!(px[0][3], 255); // busiest pixel is opaque
        assert!(px[1][3] < 255);

        let cont = ColorBy::Continuous { axis: Axis::Amp, label: "Amp".into(), range: (0.0, 10.0) };
        let mut g = Grid::new(1, 1, cont.channels());
        g.add(0, 0.0, &cont);
        g.add(0, 10.0, &cont);
        assert_eq!(&cont.rgba(&g)[0][..3], &viridis_lut()[128][..3]); // mean 0.5
    }

    #[test]
    fn transpose_and_dilate() {
        let mut g = Grid::new(3, 2, 1); // column-major: index = x * h + y
        g.counts = vec![1, 2, 3, 4, 5, 6];
        g.sums = vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0];
        let r = g.from_col_major();
        assert_eq!(r.counts, vec![1, 3, 5, 2, 4, 6]);
        assert_eq!(r.sums, vec![10.0, 30.0, 50.0, 20.0, 40.0, 60.0]);
        let mut d = r.clone();
        d.dilate(1, 0);
        assert_eq!(d.counts, vec![3, 5, 5, 4, 6, 6]);
        assert_eq!(d.sums, vec![30.0, 50.0, 50.0, 40.0, 60.0, 60.0]);
    }
}
