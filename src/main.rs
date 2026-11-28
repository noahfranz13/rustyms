//! rustyms command-line interface. Parameter names follow plotms.

use anyhow::Result;
use clap::Parser;
use rustyms::average::AvgArgs;
use rustyms::color::ColorBy;
use rustyms::iter::IterArgs;
use rustyms::select::SelectionArgs;
use rustyms::{PlotRequest, plot};
use std::path::PathBuf;
use std::time::Instant;

/// Fast density plots of CASA Measurement Sets.
///
/// Axis, data column and selection names follow plotms, e.g.
///   rustyms my.ms --xaxis uvwave --yaxis amp --ydatacolumn corrected --spw 0:10~50 --antenna 'ea01&ea02'
#[derive(Parser)]
#[command(version, verbatim_doc_comment)]
struct Cli {
    /// Measurement Set to plot
    vis: PathBuf,

    /// X axis: time, uvdist, uvwave, u/v/w, uwave/vwave/wwave, freq, chan, scan, field, spw, corr,
    /// ant1, ant2, baseline, row, interval, observation, intent, feed1, feed2, amp, phase, real,
    /// imag, wt, wtamp, wtsp, sigma, sigmasp, flag, flagrow
    #[arg(long, default_value = "time")]
    xaxis: String,
    /// Y axis (same choices as --xaxis)
    #[arg(long, default_value = "amp")]
    yaxis: String,

    /// Data column for a visibility x axis: data, corrected, model, corrected-model,
    /// data-model, corrected/model, data/model (append _scalar or _vector)
    #[arg(long, default_value = "data")]
    xdatacolumn: String,
    /// Data column for a visibility y axis (same choices as --xdatacolumn)
    #[arg(long, default_value = "data")]
    ydatacolumn: String,

    /// Color pixels by a third axis (same choices as --xaxis) instead of by density.
    /// Category axes (scan, field, spw, corr, ant1, ...) get distinct colors;
    /// others show the mean value per pixel. Visibility axes use --ydatacolumn.
    #[arg(long, default_value = "none")]
    coloraxis: String,

    /// Fields by ID or name, e.g. 0,2 or 3C286 or J1*
    #[arg(long, default_value = "")]
    field: String,
    /// Spectral windows and channels, e.g. 0,1 or 0:10~50;60~100
    #[arg(long, default_value = "")]
    spw: String,
    /// Time range, e.g. 12:00:00~12:30:00 or 2026/01/01/12:00:00+0:10:00
    #[arg(long, default_value = "")]
    timerange: String,
    /// uv range, e.g. 0~1000 (m), <5km, 10~50klambda
    #[arg(long, default_value = "")]
    uvrange: String,
    /// Antennas/baselines, e.g. ea01,ea02 or ea01&ea02 or !ea05
    #[arg(long, default_value = "")]
    antenna: String,
    /// Scan numbers, e.g. 1~3,7
    #[arg(long, default_value = "")]
    scan: String,
    /// Correlations, e.g. RR,LL
    #[arg(long, default_value = "")]
    correlation: String,
    /// Array IDs
    #[arg(long, default_value = "")]
    array: String,
    /// Observation IDs
    #[arg(long, default_value = "")]
    observation: String,
    /// Scan intents by STATE ID or OBS_MODE glob, e.g. *PHASE*
    #[arg(long, default_value = "")]
    intent: String,
    /// Feed IDs (same syntax as --antenna)
    #[arg(long, default_value = "")]
    feed: String,

    /// Average over this many seconds (within scans and fields unless --avgscan/--avgfield)
    #[arg(long, default_value = "", help_heading = "Averaging")]
    avgtime: String,
    /// Average this many channels together
    #[arg(long, default_value = "", help_heading = "Averaging")]
    avgchannel: String,
    /// With --avgtime, average across scan boundaries
    #[arg(long, help_heading = "Averaging")]
    avgscan: bool,
    /// With --avgtime, average across field boundaries
    #[arg(long, help_heading = "Averaging")]
    avgfield: bool,
    /// Average matching channel numbers across spectral windows
    #[arg(long, help_heading = "Averaging")]
    avgspw: bool,
    /// Average amplitudes/phases instead of complex values (scalar averaging)
    #[arg(long, help_heading = "Averaging")]
    scalar: bool,

    /// Make one plot panel per value of: scan, field, spw, baseline, antenna, time, corr
    #[arg(long, default_value = "none", help_heading = "Iteration")]
    iteraxis: String,
    /// Panel rows per page
    #[arg(long, default_value_t = 1, help_heading = "Iteration")]
    gridrows: usize,
    /// Panel columns per page
    #[arg(long, default_value_t = 1, help_heading = "Iteration")]
    gridcols: usize,
    /// Give all panels the same x range
    #[arg(long, help_heading = "Iteration")]
    xselfscale: bool,
    /// Give all panels the same y range
    #[arg(long, help_heading = "Iteration")]
    yselfscale: bool,
    /// Draw the x axis only on the bottom panel of each column (needs --xselfscale)
    #[arg(long, help_heading = "Iteration")]
    xsharedaxis: bool,
    /// Draw the y axis only on the left panel of each row (needs --yselfscale)
    #[arg(long, help_heading = "Iteration")]
    ysharedaxis: bool,

    /// Output PNG; with several pages, _1, _2, ... are appended (zero-padded) [default: <yaxis>_vs_<xaxis>.png]
    #[arg(long)]
    plotfile: Option<PathBuf>,
    /// Image width in pixels
    #[arg(long, default_value_t = 1200)]
    width: u32,
    /// Image height in pixels
    #[arg(long, default_value_t = 800)]
    height: u32,

    /// Open an interactive window (zoom, pan, change axes and selection) instead of writing a PNG
    #[arg(long)]
    gui: bool,
}

fn main() -> Result<()> {
    let c = Cli::parse();
    let plotfile = c.plotfile.unwrap_or_else(|| format!("{}_vs_{}.png", c.yaxis, c.xaxis).replace(['/', '*'], "_").into());
    let req = PlotRequest {
        vis: c.vis,
        xaxis: c.xaxis,
        yaxis: c.yaxis,
        xdatacolumn: c.xdatacolumn,
        ydatacolumn: c.ydatacolumn,
        coloraxis: c.coloraxis,
        selection: SelectionArgs {
            field: c.field,
            spw: c.spw,
            timerange: c.timerange,
            uvrange: c.uvrange,
            antenna: c.antenna,
            scan: c.scan,
            correlation: c.correlation,
            array: c.array,
            observation: c.observation,
            intent: c.intent,
            feed: c.feed,
        },
        averaging: AvgArgs {
            avgtime: c.avgtime,
            avgchannel: c.avgchannel,
            avgscan: c.avgscan,
            avgfield: c.avgfield,
            avgspw: c.avgspw,
            scalar: c.scalar,
        },
        iteration: IterArgs {
            iteraxis: c.iteraxis,
            gridrows: c.gridrows,
            gridcols: c.gridcols,
            xselfscale: c.xselfscale,
            yselfscale: c.yselfscale,
            xsharedaxis: c.xsharedaxis,
            ysharedaxis: c.ysharedaxis,
        },
        plotfile,
        width: c.width,
        height: c.height,
    };

    if c.gui {
        return rustyms::gui::run(req);
    }
    let t0 = Instant::now();
    let s = plot(&req)?;
    for w in &s.warnings {
        eprintln!("warning: {w}");
    }
    let files = match s.files.as_slice() {
        [one] => one.display().to_string(),
        many => format!("{} files: {} ... {}", many.len(), many[0].display(), many[many.len() - 1].display()),
    };
    let panels = if s.npanels > 1 { format!(" in {} panels", s.npanels) } else { String::new() };
    println!("plotted {} samples{panels} in {:.2}s -> {files}", s.nsamples, t0.elapsed().as_secs_f64());
    println!("x range: [{}, {}]", s.xrange.0, s.xrange.1);
    println!("y range: [{}, {}]", s.yrange.0, s.yrange.1);
    match &s.color {
        ColorBy::Density => {}
        ColorBy::Continuous { label, range, .. } => println!("color: {label}, range [{}, {}]", range.0, range.1),
        ColorBy::Categorical { label, values, .. } => println!("color: {label}, {} categories", values.len()),
    }
    Ok(())
}
