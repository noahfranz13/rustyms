//! rustyms prototype: rasterized amplitude vs. uv-distance plot of a Measurement Set.
//!
//! Instead of drawing every visibility as a point (plotms), we bin all unflagged
//! samples into a pixel grid and color each pixel by log(count).

use anyhow::{Context, Result};
use plotters::prelude::*;
use plotters::style::colors::colormaps::ViridisRGB;
use rubbl_casatables::{Complex, Table, TableOpenMode};
use std::time::Instant;

const FONT: &str = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let ms = args.next().context("usage: rustyms <ms> [out.png]")?;
    let out = args.next().unwrap_or_else(|| "amp_uvdist.png".into());

    let font: &'static [u8] = Box::leak(std::fs::read(FONT).context(FONT)?.into_boxed_slice());
    plotters::style::register_font("sans-serif", FontStyle::Normal, font)
        .map_err(|_| anyhow::anyhow!("bad font {FONT}"))?;

    let t_all = Instant::now();
    let mut t = Table::open(&ms, TableOpenMode::Read)?;
    let nrow = t.n_rows();

    // uv-distance (meters) per row.
    let t0 = Instant::now();
    let mut uvdist = Vec::with_capacity(nrow as usize);
    for r in 0..nrow {
        let uvw: Vec<f64> = t.get_cell_as_vec("UVW", r)?;
        uvdist.push((uvw[0] * uvw[0] + uvw[1] * uvw[1]).sqrt());
    }
    let xmax = uvdist.iter().cloned().fold(0.0, f64::max);
    println!("read UVW:           {:.2}s", t0.elapsed().as_secs_f64());

    // Pass 1: amplitude range of unflagged data, so no point falls off the plot.
    let t0 = Instant::now();
    let mut ymax = 0f32;
    for_each_unflagged(&mut t, nrow, |_, amp| ymax = ymax.max(amp))?;
    println!("pass 1 (amp range): {:.2}s", t0.elapsed().as_secs_f64());

    let root = BitMapBackend::new(&out, (1200, 800)).into_drawing_area();
    root.fill(&WHITE)?;
    let mut chart = ChartBuilder::on(&root)
        .caption(format!("{}: DATA", ms.trim_end_matches('/').rsplit('/').next().unwrap()), ("sans-serif", 20))
        .margin(15)
        .x_label_area_size(50)
        .y_label_area_size(70)
        .build_cartesian_2d(0.0..xmax, 0.0..ymax as f64)?;
    chart.configure_mesh().disable_mesh().x_desc("UV distance (m)").y_desc("Amplitude").draw()?;

    // Pass 2: bin into a grid matching the plot area's pixels.
    let t0 = Instant::now();
    let (w, h) = chart.plotting_area().dim_in_pixel();
    let mut counts = vec![0u32; (w * h) as usize];
    let (sx, sy) = ((w - 1) as f64 / xmax, (h - 1) as f64 / ymax as f64);
    let mut nvis = 0u64;
    for_each_unflagged(&mut t, nrow, |r, amp| {
        let px = (uvdist[r as usize] * sx) as u32;
        let py = (h - 1) - (amp as f64 * sy) as u32; // row 0 is the top
        counts[(py * w + px) as usize] += 1;
        nvis += 1;
    })?;
    println!("pass 2 (binning):   {:.2}s  ({nvis} unflagged samples)", t0.elapsed().as_secs_f64());

    // Color by log(count); empty pixels stay white.
    let lmax = (*counts.iter().max().unwrap_or(&1) as f64).ln_1p();
    let mut rgb = Vec::with_capacity(counts.len() * 3);
    for &c in &counts {
        let col = if c == 0 { WHITE } else { ViridisRGB::get_color_normalized((c as f64).ln_1p(), 0.0, lmax) };
        rgb.extend_from_slice(&[col.0, col.1, col.2]);
    }
    let img = BitMapElement::with_owned_buffer((0.0, ymax as f64), (w, h), rgb).context("raster size")?;
    chart.draw_series(std::iter::once(img))?;
    root.present()?;

    println!("total:              {:.2}s  -> {out}", t_all.elapsed().as_secs_f64());
    Ok(())
}

/// Call `f(row, amplitude)` for every unflagged sample in the DATA column.
fn for_each_unflagged(t: &mut Table, nrow: u64, mut f: impl FnMut(u64, f32)) -> Result<()> {
    for r in 0..nrow {
        let data: Vec<Complex<f32>> = t.get_cell_as_vec("DATA", r)?;
        let flag: Vec<bool> = t.get_cell_as_vec("FLAG", r)?;
        for (d, &fl) in data.iter().zip(&flag) {
            if !fl {
                f(r, (d.re * d.re + d.im * d.im).sqrt()); // much faster than d.norm() (hypot)
            }
        }
    }
    Ok(())
}
