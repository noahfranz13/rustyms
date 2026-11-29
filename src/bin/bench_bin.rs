//! Time loading samples into memory and re-binning them (what the GUI does on zoom).
use anyhow::Result;
use rustyms::{BinView, PlotRequest, Samples};
use std::time::Instant;

fn main() -> Result<()> {
    let vis = std::env::args().nth(1).expect("usage: bench_bin <ms> [coloraxis] [xaxis]");
    let req = PlotRequest {
        vis: vis.into(),
        xaxis: std::env::args().nth(3).unwrap_or("uvdist".into()),
        yaxis: "amp".into(),
        xdatacolumn: "data".into(),
        ydatacolumn: "data".into(),
        coloraxis: std::env::args().nth(2).unwrap_or_default(),
        selection: Default::default(),
        averaging: Default::default(),
        iteration: Default::default(),
        plotfile: "unused.png".into(),
        width: 0,
        height: 0,
    };
    let t0 = Instant::now();
    let s = Samples::load(&req, None)?;
    let binned = if s.binned() { " (binned: too many for memory)" } else { "" };
    println!("load {} samples{binned}: {:.2}s", s.len(), t0.elapsed().as_secs_f64());
    let (xr, yr) = s.panel_ranges(0);
    let zoom = ((xr.0 + xr.1) / 2.0, (xr.0 + xr.1) / 2.0 + (xr.1 - xr.0) / 50.0);
    for (name, x) in [("full view", xr), ("50x zoom ", zoom)] {
        for _ in 0..3 {
            let t0 = Instant::now();
            let counts = s.bin(0, x, yr, 1600, 1000);
            let n: u64 = counts.counts.iter().map(|&c| c as u64).sum();
            println!("bin {name} 1600x1000: {:6.1} ms ({n} in view)", t0.elapsed().as_secs_f64() * 1e3);
        }
    }
    if s.binned() {
        let view = BinView { x: zoom, y: yr, w: 1600, h: 1000 };
        let t0 = Instant::now();
        let g = s.refine(&[(0, view)], None, &|| false)?;
        let n: u64 = g[0].counts.iter().map(|&c| c as u64).sum();
        println!("refine 50x zoom by re-reading: {:.2}s ({n} in view)", t0.elapsed().as_secs_f64());
    }
    Ok(())
}
