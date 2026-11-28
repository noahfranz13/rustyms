# rustyms

Fast density plots of CASA Measurement Sets, with plotms-style axes, data
columns and data selection. I/O goes through
[rubbl_casatables](https://docs.rs/rubbl_casatables).

Instead of drawing every visibility as a point like plotms does, rustyms bins all selected
samples into the plot's pixel grid and colors each pixel by log(count). On a
6.9 GB simulated VLA MS (259M samples), amplitude vs. uv distance takes about 7 s
and 20 MB of memory, versus 72.5 s for the same plotms export.

> [!WARNING]
> This is a prototype! It may not behave identically to CASA's plotms.
> I have limited experience with `rust`. This is mostly vibe coded and I am learning by reading. 

## Build

```bash
cargo build --release
```

The first build compiles casacore through rubbl, which takes a couple of
minutes. Plots use the DejaVu Sans font from `/usr/share/fonts`.

## Usage

```bash
rustyms my.ms --xaxis uvwave --yaxis amp --ydatacolumn corrected \
    --spw '0:10~50' --antenna 'ea01&ea02' --plotfile amp_uvwave.png
```

Run `rustyms --help` for all options. Parameter names follow plotms.

### Color axis

By default pixels are colored by how many samples land in them. `--coloraxis`
colors them by a third axis instead (any axis from the list below), with a
legend beside the plot:

```bash
rustyms my.ms --xaxis uvdist --yaxis amp --coloraxis field
rustyms my.ms --xaxis time --yaxis phase --ydatacolumn corrected --coloraxis amp
```

- **Category axes** (`scan`, `field`, `spw`, `corr`, `ant1`, `ant2`,
  `observation`, `intent`, `feed1`, `feed2`, `flag`, `flagrow`): each value
  gets a color (10 colors, repeated), and a pixel shows the count-weighted
  blend of the categories in it, so overlaps show as mixed colors.
- **Other axes** (`time`, `amp`, `freq`, `uvdist`, `chan`, `baseline`, …): a
  pixel shows the mean value of its samples on the viridis colormap.
- A visibility color axis (`amp`, `phase`, …) uses `--ydatacolumn`.
- Sparse pixels are drawn fainter, so the density stays visible.

### Interactive window

```bash
rustyms my.ms --gui --xaxis uvdist --yaxis amp
```

`--gui` opens a window instead of writing a PNG, pre-filled from the other
flags. The side panel has the axes, data columns, color axis and selection fields; press
**Plot** (or Enter) to load. Controls: scroll to zoom, drag to pan,
right-drag to box-zoom, double-click to reset.

The selected samples are loaded into memory once (8 bytes per sample, sorted
by x). Each zoom or pan re-bins only the visible samples on all cores, in the
background, while the previous image stretches to the new view. On the 259M-sample
benchmark MS, the first plot appears after about 6 s (plotms: 72.5 s), and
each zoom step re-draws in about 80–140 ms on a 12-core laptop CPU.

**Axes:** `scan`, `field`, `time`, `interval`, `spw`, `chan`, `freq`, `corr`,
`ant1`, `ant2`, `baseline`, `row`, `observation`, `intent`, `feed1`, `feed2`,
`amp`, `phase`, `real`, `imag`, `wt`, `wtamp`, `wtsp`, `sigma`, `sigmasp`,
`flag`, `flagrow`, `uvdist`, `uvwave`, `u`, `v`, `w`, `uwave`, `vwave`, `wwave`
(plus plotms's aliases, such as `amplitude` or `uvdist_l`).

**Data columns** (`--xdatacolumn`, `--ydatacolumn`): `data`, `corrected`,
`model`, and the residuals `corrected-model`, `data-model`, `corrected/model`,
`data/model`, each with an optional `_vector` (combine, then take amp/phase)
or `_scalar` (take amp/phase, then combine) suffix. `corrected` falls back to
`data` with a warning if there's no CORRECTED_DATA column.

**Selection:** `--field`, `--spw`, `--timerange`, `--uvrange`, `--antenna`,
`--scan`, `--correlation`, `--array`, `--observation`, `--intent`, `--feed`,
using CASA MSSelection syntax. See the top of [src/select.rs](src/select.rs) for
the supported forms.

Flagged data is not plotted, unless an axis is `flag` or `flagrow`.

## Not supported yet

- Axes that need coordinate conversions (`azimuth`, `elevation`, `hourang`,
  `parang`, `vel`, the `ant-*` axes), plus `antenna`, calibration-table axes
  and ephemeris axes
- `float` data column (FLOAT_DATA), averaging, iteration, flagging, and
  exporting from the GUI
- Frequency-based spw selection and TaQL (`msselect`)
- Calibration tables

## Testing

```bash
cargo test
python3 tests/make_test_ms.py /path/to/test.ms
python3 tests/verify.py target/release/rustyms /path/to/test.ms
```

`make_test_ms.py` simulates a small, varied MS with casatools.
`verify.py` checks 55 combinations of axes, data columns and selections
against casatools. Row selection comes from casacore's own MSSelection; plotted sample
counts must match exactly and data ranges to float32 precision.

`bench/` has the I/O and plotms timing scripts. `cargo run --release --bin
bench_bin <ms>` times loading samples and re-binning them, as the GUI does.
