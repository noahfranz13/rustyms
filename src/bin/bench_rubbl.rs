//! Time reading MS columns through rubbl_casatables.
use anyhow::Result;
use rubbl_casatables::{Complex, Table, TableOpenMode};
use std::time::Instant;

fn main() -> Result<()> {
    let path = std::env::args().nth(1).expect("usage: bench_rubbl <ms>");
    let mut t = Table::open(&path, TableOpenMode::Read)?;
    let nrow = t.n_rows();

    let t0 = Instant::now();
    let mut nbytes = 0usize;
    let mut acc = 0f32;
    for r in 0..nrow {
        let cell: Vec<Complex<f32>> = t.get_cell_as_vec("DATA", r)?;
        nbytes += cell.len() * 8;
        acc += cell[0].re;
    }
    let dt = t0.elapsed().as_secs_f64();
    println!("DATA get_cell_as_vec per row: {dt:.2}s  {:.2} GB/s  (chk {acc})", nbytes as f64 / dt / 1e9);

    let t0 = Instant::now();
    let mut acc = 0f64;
    for r in 0..nrow {
        let uvw: Vec<f64> = t.get_cell_as_vec("UVW", r)?;
        acc += uvw[0];
    }
    println!("UVW  get_cell_as_vec per row: {:.2}s  (chk {acc})", t0.elapsed().as_secs_f64());

    let t0 = Instant::now();
    let mut nf = 0usize;
    for r in 0..nrow {
        let flag: Vec<bool> = t.get_cell_as_vec("FLAG", r)?;
        nf += flag.iter().filter(|&&f| f).count();
    }
    println!("FLAG get_cell_as_vec per row: {:.2}s  ({nf} flagged)", t0.elapsed().as_secs_f64());

    let t0 = Instant::now();
    let time: Vec<f64> = t.get_col_as_vec("TIME")?;
    println!("TIME get_col_as_vec:          {:.3}s  ({} rows)", t0.elapsed().as_secs_f64(), time.len());
    Ok(())
}
