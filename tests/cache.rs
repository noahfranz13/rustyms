//! Plots read through the GUI's row cache must match plots read from disk.
//!
//! Needs the test MS from tests/make_test_ms.py:
//!     RUSTYMS_TEST_MS=/path/to/test.ms cargo test --release --test cache
//!
//! One test function: the row cache is process-wide.

use rustyms::average::AvgArgs;
use rustyms::select::SelectionArgs;
use rustyms::{PlotRequest, Samples};

fn request(ms: &str, xaxis: &str, yaxis: &str, selection: SelectionArgs, averaging: AvgArgs) -> PlotRequest {
    PlotRequest {
        vis: ms.into(),
        xaxis: xaxis.into(),
        yaxis: yaxis.into(),
        xdatacolumn: "data".into(),
        ydatacolumn: "data".into(),
        coloraxis: "corr".into(),
        selection,
        averaging,
        iteration: Default::default(),
        plotfile: "unused.png".into(),
        width: 0,
        height: 0,
    }
}

/// Same samples: counts and ranges, and the same pixels when binned. Which
/// thread reads which rows varies between runs, which changes the f32
/// offsets samples are stored with, so a few right on a pixel edge may land
/// on its other side (as between two reads from disk).
fn same(a: &Samples, b: &Samples, case: &str) {
    assert_eq!((a.len(), a.xrange, a.yrange), (b.len(), b.xrange, b.yrange), "{case}");
    let (x, y) = a.panel_ranges(0);
    let (ga, gb) = (a.bin(0, x, y, 300, 200), b.bin(0, x, y, 300, 200));
    let moved: u64 = ga.counts.iter().zip(&gb.counts).map(|(&p, &q)| p.abs_diff(q) as u64).sum();
    assert!(moved * 10_000 <= a.len() as u64, "{case}: {moved} of {} samples in other pixels", a.len());
}

#[test]
fn cached_plots_match_disk() {
    let Ok(ms) = std::env::var("RUSTYMS_TEST_MS") else {
        eprintln!("skipping: set RUSTYMS_TEST_MS to the MS from tests/make_test_ms.py");
        return;
    };
    let spw0 = || SelectionArgs { spw: "0".into(), ..Default::default() };
    let avg = || AvgArgs { avgtime: "30".into(), avgchannel: "4".into(), ..Default::default() };
    let later = [
        ("other axes", request(&ms, "uvdist", "phase", Default::default(), Default::default())),
        ("narrower selection", request(&ms, "chan", "real", spw0(), Default::default())),
        ("averaging", request(&ms, "time", "amp", Default::default(), avg())),
    ];
    // From disk, before the cache is on.
    let disk: Vec<Samples> = later.iter().map(|(_, r)| Samples::load(r, None).unwrap()).collect();
    assert_eq!(rustyms::row_cache_bytes(), 0);

    rustyms::enable_row_cache();
    let first = request(&ms, "time", "amp", Default::default(), Default::default());
    Samples::load(&first, None).unwrap();
    let bytes = rustyms::row_cache_bytes();
    assert!(bytes > 0, "the first plot should have filled the cache");
    for ((case, req), disk) in later.iter().zip(&disk) {
        same(&Samples::load(req, None).unwrap(), disk, case);
        assert_eq!(rustyms::row_cache_bytes(), bytes, "{case}: should have read the cache, not rebuilt it");
    }
}
