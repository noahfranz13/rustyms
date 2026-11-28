//! Each iteration panel must hold exactly the samples that the equivalent
//! data selection gives (selection itself is checked against casatools by
//! tests/verify.py).
//!
//! Needs the test MS from tests/make_test_ms.py:
//!     RUSTYMS_TEST_MS=/path/to/test.ms cargo test --release --test iteration

use rustyms::average::AvgArgs;
use rustyms::iter::IterArgs;
use rustyms::select::SelectionArgs;
use rustyms::{PlotRequest, Samples};
use std::sync::Mutex;

/// casacore's table system isn't thread-safe, and the test harness runs
/// tests in parallel threads: take this lock around everything that reads.
static CASACORE: Mutex<()> = Mutex::new(());

fn test_ms() -> Option<String> {
    let ms = std::env::var("RUSTYMS_TEST_MS").ok();
    if ms.is_none() {
        eprintln!("skipping: set RUSTYMS_TEST_MS to the MS from tests/make_test_ms.py");
    }
    ms
}

fn request(ms: &str, iteraxis: &str, selection: SelectionArgs, averaging: AvgArgs) -> PlotRequest {
    PlotRequest {
        vis: ms.into(),
        xaxis: "time".into(),
        yaxis: "amp".into(),
        xdatacolumn: "data".into(),
        ydatacolumn: "data".into(),
        coloraxis: String::new(),
        selection,
        averaging,
        iteration: IterArgs { iteraxis: iteraxis.into(), ..Default::default() },
        plotfile: "unused.png".into(),
        width: 0,
        height: 0,
    }
}

/// Check every panel (or the first `limit`) of an iteration against a selection.
fn check(ms: &str, iteraxis: &str, averaging: AvgArgs, limit: usize, select: impl Fn(&str) -> SelectionArgs) {
    let it = Samples::load(&request(ms, iteraxis, SelectionArgs::default(), averaging.clone()), None).unwrap();
    let all = Samples::load(&request(ms, "", SelectionArgs::default(), averaging.clone()), None).unwrap();
    assert!(it.panels().len() > 1, "{iteraxis}: expected several panels");
    if iteraxis != "antenna" {
        assert_eq!(it.len(), all.len(), "{iteraxis}: panels must add up to the whole plot");
    }
    for panel in it.panels().iter().take(limit) {
        let value = panel.label.split_once(": ").unwrap().1;
        let one = Samples::load(&request(ms, "", select(value), averaging.clone()), None).unwrap();
        assert_eq!(panel.len(), one.len(), "{iteraxis} panel '{}'", panel.label);
        assert_eq!((panel.xrange, panel.yrange), (one.xrange, one.yrange), "{iteraxis} panel '{}'", panel.label);
    }
}

#[test]
fn panels_match_selections() {
    let _lock = CASACORE.lock().unwrap();
    let Some(ms) = test_ms() else { return };
    let none = AvgArgs::default;
    check(&ms, "scan", none(), usize::MAX, |v| SelectionArgs { scan: v.into(), ..Default::default() });
    check(&ms, "field", none(), usize::MAX, |v| SelectionArgs { field: v.into(), ..Default::default() });
    check(&ms, "spw", none(), usize::MAX, |v| SelectionArgs { spw: v.into(), ..Default::default() });
    check(&ms, "corr", none(), usize::MAX, |v| SelectionArgs { correlation: v.into(), ..Default::default() });
    // Baseline "A-B": both orders are the same baseline; A-A is the autocorrelation.
    check(&ms, "baseline", none(), 30, |v| {
        let (a, b) = v.split_once('-').unwrap();
        let antenna = if a == b { format!("{a}&&&") } else { format!("{a}&{b}") };
        SelectionArgs { antenna, ..Default::default() }
    });
    // An antenna's panel has all its baselines, including its autocorrelation.
    check(&ms, "antenna", none(), 5, |v| SelectionArgs { antenna: format!("{v};{v}&&&"), ..Default::default() });
}

#[test]
fn panels_match_selections_when_averaging() {
    let _lock = CASACORE.lock().unwrap();
    let Some(ms) = test_ms() else { return };
    let avg = || AvgArgs { avgtime: "30".into(), avgchannel: "4".into(), ..Default::default() };
    check(&ms, "scan", avg(), usize::MAX, |v| SelectionArgs { scan: v.into(), ..Default::default() });
    check(&ms, "corr", avg(), usize::MAX, |v| SelectionArgs { correlation: v.into(), ..Default::default() });
}
