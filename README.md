# rustyms

Fast density plots of CASA Measurement Sets, with plotms-style axes, data
columns and data selection. I/O goes through
[rubbl_casatables](https://docs.rs/rubbl_casatables).

Instead of drawing every visibility as a point like plotms does, rustyms bins all selected
samples into the plot's pixel grid and colors each pixel by log(count). On a
6.9 GB simulated VLA MS (259M samples), amplitude vs. uv distance takes about 7 s
and 20 MB of memory, versus 72.5 s for the same plotms export.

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
- `float` data column (FLOAT_DATA), averaging, iteration, interactive GUI and
  flagging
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

`bench/` has the I/O and plotms timing scripts.
