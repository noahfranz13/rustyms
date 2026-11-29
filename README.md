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
minutes. Like rubbl, it needs a C++ compiler: a small C++ file
([src/blockread.cc](src/blockread.cc)) reads blocks of rows in one casacore
call, which is much faster than rubbl's one-cell-at-a-time reads. Plots use the DejaVu Sans font from `/usr/share/fonts`.

## Usage

```bash
rustyms my.ms --xaxis uvwave --yaxis amp --ydatacolumn corrected \
    --spw '0:10~50' --antenna 'ea01&ea02' --plotfile amp_uvwave.png
```

Run `rustyms --help` for all options. Parameter names follow plotms.

### Python and CASA

rustyms can also be called from Python, for example inside CASA:

```python
import rustyms

summary = rustyms.plot("my.ms", xaxis="uvwave", yaxis="amp", ydatacolumn="corrected",
                       spw="0:10~50", correlation="RR,LL", avgchannel=4,
                       plotfile="amp_uvwave.png")
print(summary["nsamples"], summary["files"])

rustyms.plot("my.ms", xaxis="time", yaxis="amp", gui=True)  # interactive window
```

`rustyms.plot` takes the same parameters as the command line, as keyword
arguments with the same defaults (`help(rustyms.plot)` lists them).
Selections also accept numbers and lists (`spw=[0, 2]`, `scan=3`). It
returns a summary dict: `nsamples`, `npanels`, `files` (the PNGs written),
`xrange`, `yrange`, `color`, `warnings` (also issued as Python warnings) and
`seconds`. Bad arguments or unreadable data raise `RuntimeError`.

With `gui=True` it opens the interactive window as a separate program and
returns its process (a `subprocess.Popen`) right away, so CASA stays usable
while the window is open. The window runs as the `rustyms` program installed
with the package, rather than inside Python: Pythons that bundle their own
libraries (conda's, CASA's) can load X11 libraries that don't work with the
system's graphics drivers.

#### Installing the Python package

1. **Get the tools.** You need Rust (from [rustup.rs](https://rustup.rs)), a C++
   compiler (e.g. `g++`, for the casacore that rubbl bundles) and
   [maturin](https://www.maturin.rs), which builds Python packages from Rust:

   ```bash
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   python3 -m pip install maturin
   ```

2. **Get the code and build the package:**

   ```bash
   git clone https://github.com/noahfranz13/rustyms.git
   cd rustyms
   ./python/build_wheel.sh
   ```

   The first build compiles casacore and takes a few minutes. It writes a
   wheel file to `target/wheels/`, e.g.
   `rustyms-0.1.0-cp38-abi3-manylinux_2_38_x86_64.whl`, holding the Python
   module and the `rustyms` program.

3. **Find the Python your CASA runs on.** Start CASA (or the Python where you
   `import casatools`) and run:

   ```python
   import sys; print(sys.executable)
   ```

4. **Install the wheel with that Python's pip,** using the path it printed:

   ```bash
   /path/to/that/python3 -m pip install target/wheels/rustyms-*.whl
   ```

   For a monolithic CASA (the `casa` tarball), you can also do it from inside
   CASA, which uses CASA's own Python:

   ```python
   import subprocess, sys
   subprocess.run([sys.executable, "-m", "pip", "install", "/path/to/rustyms/target/wheels/rustyms-0.1.0-cp38-abi3-manylinux_2_38_x86_64.whl"])
   ```

5. **Check it** (in CASA, or that Python):

   ```python
   import rustyms
   help(rustyms.plot)
   ```

Installing also puts the `rustyms` command in that Python's `bin` folder. If
you installed the command with `cargo install` too, whichever comes first on
your `PATH` runs. To update, pull and rebuild, then reinstall with
`python3 -m pip install --force-reinstall target/wheels/rustyms-*.whl`. To
remove it, run `python3 -m pip uninstall rustyms`.

If pip says the wheel `is not a supported wheel on this platform`, that
Python or system is older than the wheel needs: check the Python version
(`import sys; print(sys.version)`, 3.8 or newer) and, for a wheel built
elsewhere, the glibc version (`ldd --version`) against the `manylinux_2_NN`
in the wheel's name. CASA 6.6, for example, runs Python 3.8.

**Sharing a wheel:** one wheel works with any Python 3.8 or newer (check
CASA's with `import sys; print(sys.version)`). It's built for the system it was built on: Linux on
the same kind of processor, with a glibc at least as new (2.38 for the
example name above, from the `manylinux_2_38` in it). For older systems,
such as many clusters, build it on one of those machines. Only Linux has
been tested.

rustyms bundles its own copy of casacore (through rubbl, with renamed
symbols), so it works alongside casatools in the same session.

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

### Averaging

```bash
rustyms my.ms --xaxis uvdist --yaxis amp --ydatacolumn corrected --avgtime 60 --avgchannel 8
```

- `--avgtime <s>`: average this many seconds, within scans and fields unless
  `--avgscan` / `--avgfield`.
- `--avgchannel <n>`: average `n` channels into one; the chan axis becomes
  "Average Channel" (0, 1, …). Leftover channels that don't fill a whole bin
  are dropped.
- `--avgspw`: average matching channel numbers across spectral windows.
- `--scalar`: average amplitudes, phases, etc. instead of complex values.

As in plotms and mstransform:
- Each column is a weighted average: WEIGHT_SPECTRUM (or WEIGHT) for corrected
  data, 1/SIGMA_SPECTRUM² (or 1/SIGMA²) for raw and model data.
- If a bin has any unflagged data, only that is averaged.
- Weight axes show the sum of the weights.
- Scan, field, spw and row come from a bin's first row; time, UVW and
  frequency are means.
- Weight axes can't be plotted with `--avgspw` or `--scalar`.

### Iteration

```bash
rustyms my.ms --xaxis time --yaxis amp --iteraxis antenna --gridrows 3 --gridcols 3 \
    --xselfscale --yselfscale --xsharedaxis --ysharedaxis
```

`--iteraxis` (`scan`, `field`, `spw`, `baseline`, `antenna`, `time`, `corr`)
makes one panel per value, laid out `--gridrows` x `--gridcols` per page. Each
page is its own PNG (`plot_1.png`, `plot_2.png`, …, zero-padded past 9 pages), with panel titles like
"Scan: 3".
- Antenna iteration puts each baseline in both of its antennas' panels.
- `--xselfscale` / `--yselfscale` give every panel the same range.
- `--xsharedaxis` / `--ysharedaxis` then draw axes only on the bottom row and
  left column.

### Interactive window

```bash
rustyms my.ms --gui --xaxis uvdist --yaxis amp
```

`--gui` opens a window instead of writing a PNG, pre-filled from the other
flags. The side panel has the axes, data columns, color axis, selection,
averaging and iteration settings; press **Plot** (or Enter) to load. Controls:
scroll to zoom, drag to pan, right-drag to box-zoom, double-click to reset.
With iteration, the window shows a grid of panels with Prev/Next page buttons.
With "same x/y range" the panels zoom together.

**Save PNG** writes the current page as you see it, zoomed and panned, to the
file named beside the button (pre-filled from `--plotfile`; press Enter in
the field to save too). The image is `--width` x `--height` pixels, with the
same layout and legend as the CLI's PNGs. Panels shown binned from a grid
(see below) are re-read from the data first when zoomed in past the grid, so
the PNG is never blocky.

The selected samples are loaded into memory once (8 bytes per sample, sorted
by x). Each zoom or pan re-bins only the visible samples on all cores, in the
background, while the previous image stretches to the new view. On the 259M-sample
benchmark MS, the first plot appears after about 6 s (plotms: 72.5 s), and
each zoom step re-draws in about 80–140 ms on a 12-core laptop CPU.

#### What the window keeps between plots

- **Grid and range settings** (grid rows and columns, "same x/y range",
  shared axes) apply to the shown plot right away, without reading anything.
- **Narrowing the correlation or spw selection** (say from everything to
  `LL`, or to a few whole spws) makes the new plot from the loaded samples,
  without reading: samples are kept grouped by spw and correlation. Widening
  back to anything within what was loaded works the same way. Panels shown
  binned (below) are grouped by correlation only, so only the correlation
  narrows that way there. On the 141 GB MS below, going from all
  correlations to `LL` takes about 0.1 s instead of a 40 s reload. Pressing
  Plot without changing anything reloads.
- **The MS's metadata** (the main table's scalar columns and the subtables)
  is reused by the next plot of the same MS while its files are unchanged.
- **The selection's raw data** (its visibilities, plus FLAG, WEIGHT, SIGMA and
  UVW) is kept after a plot when it fits in the memory budget alongside the
  samples. A later plot of the same rows reads it from memory instead of the
  disk: other axes or data columns already kept, a color axis, iteration,
  averaging, or a narrower selection. It's replaced by a plot that needs other
  rows or columns, and not kept at all when it doesn't fit (so a huge MS
  behaves as before). The status line shows its size. On the 259M-sample
  benchmark MS it takes 2.4 GB, and re-plotting with other axes takes about
  2 s instead of 3.3 s even with the MS already in the system's file cache.

#### Data too big for memory

By default the samples may use up to 40% of the available memory. To allow
more (or less), set `RUSTYMS_MAX_MEMORY` to a number of GB, for example:

```bash
RUSTYMS_MAX_MEMORY=12 rustyms my.ms --gui
```

When the selection could need more than that, each panel instead keeps the
samples binned on fine grids (one per correlation, up to 8192 x 8192), filled in one pass over
the data (see "How plots are binned" below). Zooming and panning resample
that grid, which is instant. Once a view is zoomed in beyond the grid's
resolution and stays put for a moment, rustyms re-reads the data in the
background and replaces the blocky image with an exact one. With a row-based
x or y axis such as `time`, `scan` or `baseline`, it only reads the rows
inside the view, so zoomed-in time ranges come back quickly. Re-reading also
keeps the samples around the view (a window twice its size) in memory when
they fit in half the budget, so zooming and panning inside that window stay
exact and instant: on the MS below, 49M kept samples re-draw in 33 ms instead
of being re-read in about 2 s. The status line
says when the panels are binned and shows the re-reading progress. With
averaging, rustyms first tries to keep the averaged samples, and switches to
the grid if they turn out not to fit.

On a 141 GB VLA MS (24M rows, 3.6 billion unflagged samples) on the same
laptop, the window opens its binned plot after 35–45 s, using about 5 GB
of memory. Zooming re-draws in 10–20 ms, and re-reading a zoomed-in time
range takes about a second. A PNG of the whole MS takes 35–40 s, with or
without averaging, and a single spw takes a few seconds.

### How plots are binned

rustyms reads the data once per plot. A pixel grid needs fixed axis limits
before samples can be binned into it, so how it does that depends on what
is known up front:

- **Both axis ranges known from the metadata, no iteration:** samples go
  straight into the PNG's pixels. Ranges are known for row-level axes
  (`time`, `scan`, `field`, `spw`, `baseline`, `antenna`, `row`, ...), `chan`,
  `freq`, `corr`, `phase` (always ±180°) and the flag axes. The frame then
  covers the whole selection, including rows or channels that turn out to be
  entirely flagged.
- **Otherwise** (for example `amp`, `uvdist` or weights, or with iteration):
  each reading thread bins into a fine grid that grows to fit the data. The
  first few thousand samples of each panel are kept exactly and set the
  starting range. When a sample falls outside the grid, the grid doubles its
  range on that side. Known axes stay fixed. Once all the data is read, the
  grids are merged into the plot's pixels. Each sample can be off by a small
  fraction of a pixel.
- **PNGs with many iteration panels**, where a fine grid per panel per
  thread would need more than 2 GB, fall back to two exact passes: one for
  the data ranges, then one into the pixels.

The sample counts and data ranges printed after a plot are always exact.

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
- `float` data column (FLOAT_DATA), baseline and antenna averaging
  (`avgbaseline`, `avgantenna`), flagging and locate
- Frequency-based spw selection and TaQL (`msselect`)
- Calibration tables

## Testing

```bash
python3 tests/make_test_ms.py /path/to/test.ms
python3 tests/make_spw_ms.py /path/to/spw.ms
RUSTYMS_TEST_MS=/path/to/test.ms cargo test --release
python3 tests/verify.py target/release/rustyms /path/to/test.ms
python3 tests/verify_avg.py target/release/rustyms /path/to/test.ms /path/to/scratch
python3 tests/verify_avg_numpy.py target/release/rustyms /path/to/test.ms /path/to/spw.ms /path/to/scratch
```

The two `make_*` scripts simulate small test MSs with casatools.
`make_test_ms.py` makes a varied one. `make_spw_ms.py` makes one with two
spws observed at the same time, for testing `--avgspw`.

In every check below, plotted sample counts must match exactly and data
ranges to float32 precision:
- `verify.py` checks 55 combinations of axes, data columns and selections
  against casatools, with row selection done by casacore's own MSSelection.
- `verify_avg.py` checks 40 averaging cases against `mstransform`, by
  comparing rustyms-averaged data with plain rustyms on mstransform's output.
- `verify_avg_numpy.py` checks `--avgspw`, `--scalar`, and weight and flag
  axes under averaging against direct numpy calculations.
- The Rust test `tests/iteration.rs` checks that every iteration panel holds
  exactly what the matching selection gives. It runs when `RUSTYMS_TEST_MS`
  is set.
- The Rust test `tests/binned.rs` loads plots both ways: every sample in
  memory, and binned on a growing grid (forced with a tiny
  `RUSTYMS_MAX_MEMORY`). Their panels, counts and ranges must match, no
  sample may land more than a pixel from where exact binning puts it, and a
  zoomed-in view re-read from the MS must bin like the in-memory samples, as
  must a smaller view inside it binned from the samples kept around it.
- The Rust test `tests/narrow.rs` checks that narrowing a loaded plot to
  fewer correlations or spws (in memory and binned), and widening it back,
  gives what loading that selection gives, and that other selection changes
  aren't treated as narrowing.
- The Rust test `tests/cache.rs` checks that plots read through the GUI's
  raw-data cache (other axes, a narrower selection, averaging) match the same
  plots read from disk, and that they used the cache rather than rebuilding it.

`bench/` has the I/O and plotms timing scripts. `cargo run --release --bin
bench_bin <ms>` times loading samples and re-binning them, as the GUI does.
