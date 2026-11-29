//! The compiled part of the rustyms Python package (`rustyms._rustyms`).
//! The `rustyms` package's `plot()` documents the parameters, fills in the
//! defaults and calls `plot` here with a dict holding all of them. (The
//! interactive window runs as the rustyms program instead; see `plot()`.)

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use rustyms::average::AvgArgs;
use rustyms::color::ColorBy;
use rustyms::iter::IterArgs;
use rustyms::select::SelectionArgs;
use rustyms::PlotRequest;
use std::time::Instant;

/// Build a plot request from the keyword arguments of `rustyms.plot`.
fn request(a: &Bound<'_, PyDict>) -> PyResult<PlotRequest> {
    let s = |k: &str| -> PyResult<String> {
        a.get_item(k)?.ok_or_else(|| PyRuntimeError::new_err(format!("missing argument {k}")))?.extract()
    };
    let b = |k: &str| -> PyResult<bool> {
        a.get_item(k)?.ok_or_else(|| PyRuntimeError::new_err(format!("missing argument {k}")))?.extract()
    };
    let n = |k: &str| -> PyResult<u64> {
        a.get_item(k)?.ok_or_else(|| PyRuntimeError::new_err(format!("missing argument {k}")))?.extract()
    };
    Ok(PlotRequest {
        vis: s("vis")?.into(),
        xaxis: s("xaxis")?,
        yaxis: s("yaxis")?,
        xdatacolumn: s("xdatacolumn")?,
        ydatacolumn: s("ydatacolumn")?,
        coloraxis: s("coloraxis")?,
        selection: SelectionArgs {
            field: s("field")?,
            spw: s("spw")?,
            timerange: s("timerange")?,
            uvrange: s("uvrange")?,
            antenna: s("antenna")?,
            scan: s("scan")?,
            correlation: s("correlation")?,
            array: s("array")?,
            observation: s("observation")?,
            intent: s("intent")?,
            feed: s("feed")?,
        },
        averaging: AvgArgs {
            avgtime: s("avgtime")?,
            avgchannel: s("avgchannel")?,
            avgscan: b("avgscan")?,
            avgfield: b("avgfield")?,
            avgspw: b("avgspw")?,
            scalar: b("scalar")?,
        },
        iteration: IterArgs {
            iteraxis: s("iteraxis")?,
            gridrows: n("gridrows")? as usize,
            gridcols: n("gridcols")? as usize,
            xselfscale: b("xselfscale")?,
            yselfscale: b("yselfscale")?,
            xsharedaxis: b("xsharedaxis")?,
            ysharedaxis: b("ysharedaxis")?,
        },
        plotfile: s("plotfile")?.into(),
        width: n("width")? as u32,
        height: n("height")? as u32,
    })
}

/// Make the PNG(s) and return a summary dict. The GIL is released while
/// plotting, so other Python threads keep running.
#[pyfunction]
fn plot<'py>(py: Python<'py>, args: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyDict>> {
    let req = request(args)?;
    let t0 = Instant::now();
    let s = py.detach(|| rustyms::plot(&req)).map_err(|e| PyRuntimeError::new_err(format!("{e:#}")))?;
    let out = PyDict::new(py);
    out.set_item("nsamples", s.nsamples)?;
    out.set_item("npanels", s.npanels)?;
    out.set_item("files", s.files.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>())?;
    out.set_item("xrange", s.xrange)?;
    out.set_item("yrange", s.yrange)?;
    let color = PyDict::new(py);
    match &s.color {
        ColorBy::Density => color.set_item("type", "density")?,
        ColorBy::Continuous { label, range, .. } => {
            color.set_item("type", "continuous")?;
            color.set_item("label", label)?;
            color.set_item("range", *range)?;
        }
        ColorBy::Categorical { label, values, .. } => {
            color.set_item("type", "categorical")?;
            color.set_item("label", label)?;
            color.set_item("categories", values.iter().map(|(_, name)| name.clone()).collect::<Vec<_>>())?;
        }
    }
    out.set_item("color", color)?;
    out.set_item("warnings", s.warnings)?;
    out.set_item("seconds", t0.elapsed().as_secs_f64())?;
    Ok(out)
}

#[pymodule]
fn _rustyms(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(plot, m)?)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
