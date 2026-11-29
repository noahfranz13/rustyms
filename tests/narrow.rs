//! Narrowing a loaded plot to fewer correlations or spws (without reading)
//! must give what loading that selection gives, in memory and binned.
//!
//! Needs the test MS from tests/make_test_ms.py:
//!     RUSTYMS_TEST_MS=/path/to/test.ms cargo test --release --test narrow
//!
//! One test function: it sets RUSTYMS_MAX_MEMORY, which is process-wide.

use rustyms::select::SelectionArgs;
use rustyms::{PlotRequest, Samples};

fn request(ms: &str, correlation: &str, spw: &str, antenna: &str) -> PlotRequest {
    PlotRequest {
        vis: ms.into(),
        xaxis: "uvdist".into(),
        yaxis: "amp".into(),
        xdatacolumn: "data".into(),
        ydatacolumn: "data".into(),
        coloraxis: String::new(),
        selection: SelectionArgs { correlation: correlation.into(), spw: spw.into(), antenna: antenna.into(), ..Default::default() },
        averaging: Default::default(),
        iteration: Default::default(),
        plotfile: "unused.png".into(),
        width: 0,
        height: 0,
    }
}

fn set_budget(gb: Option<&str>) {
    // SAFETY: this test binary has a single test, so no other thread reads the environment.
    unsafe {
        match gb {
            Some(v) => std::env::set_var("RUSTYMS_MAX_MEMORY", v),
            None => std::env::remove_var("RUSTYMS_MAX_MEMORY"),
        }
    }
}

/// Same samples as a direct load: counts and ranges, and (in memory) the
/// same pixels, give or take samples right on a pixel edge.
fn same(narrowed: &Samples, direct: &Samples, case: &str) {
    assert_eq!(narrowed.panels().len(), direct.panels().len(), "{case}");
    assert_eq!((narrowed.len(), narrowed.xrange, narrowed.yrange), (direct.len(), direct.xrange, direct.yrange), "{case}");
    if !direct.binned() {
        let (x, y) = direct.panel_ranges(0);
        let (a, b) = (narrowed.bin(0, x, y, 300, 200), direct.bin(0, x, y, 300, 200));
        let moved: u64 = a.counts.iter().zip(&b.counts).map(|(&p, &q)| p.abs_diff(q) as u64).sum();
        assert!(moved * 10_000 <= direct.len() as u64, "{case}: {moved} samples in other pixels");
    }
}

#[test]
fn narrowing_matches_loading() {
    let Ok(ms) = std::env::var("RUSTYMS_TEST_MS") else {
        eprintln!("skipping: set RUSTYMS_TEST_MS to the MS from tests/make_test_ms.py");
        return;
    };
    let load = |req: &PlotRequest| Samples::load(req, None).unwrap();

    // In memory: correlations and spws narrow; widening back gives everything again.
    set_budget(None);
    let all = load(&request(&ms, "", "", ""));
    assert!(!all.binned());
    for (case, corr, spw) in [("LL", "LL", ""), ("RR,LL", "RR,LL", ""), ("spw 1", "", "1"), ("spw 0 LL", "LL", "0")] {
        let req = request(&ms, corr, spw, "");
        same(&all.narrowed(&req).expect(case), &load(&req), case);
    }
    let ll = all.narrowed(&request(&ms, "LL", "", "")).unwrap();
    same(&ll.narrowed(&request(&ms, "", "", "")).expect("widen"), &all, "widened back");
    // Not a narrowing: other rows, or channels within a spw.
    assert!(all.narrowed(&request(&ms, "", "", "N01")).is_none(), "antenna");
    assert!(all.narrowed(&request(&ms, "", "0:0~9", "")).is_none(), "channels");

    // Binned: correlations narrow (spws don't: grids are per correlation only).
    set_budget(Some("0.001"));
    let all = load(&request(&ms, "", "", ""));
    assert!(all.binned());
    let req = request(&ms, "LL", "", "");
    let ll = all.narrowed(&req).expect("binned LL");
    same(&ll, &load(&req), "binned LL");
    assert!(all.narrowed(&request(&ms, "", "1", "")).is_none(), "binned spw");
    set_budget(None);
}
