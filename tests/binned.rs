//! Binned loading (for data that doesn't fit in memory) must agree with
//! loading every sample: same panels, counts and ranges, and re-reading a
//! zoomed view must bin it like the in-memory samples do.
//!
//! Needs the test MS from tests/make_test_ms.py:
//!     RUSTYMS_TEST_MS=/path/to/test.ms cargo test --release --test binned
//!
//! One test function: it sets RUSTYMS_MAX_MEMORY, which is process-wide.

use rustyms::iter::IterArgs;
use rustyms::{BinView, PlotRequest, Samples};

fn request(ms: &str, xaxis: &str, coloraxis: &str, iteraxis: &str) -> PlotRequest {
    PlotRequest {
        vis: ms.into(),
        xaxis: xaxis.into(),
        yaxis: "amp".into(),
        xdatacolumn: "data".into(),
        ydatacolumn: "data".into(),
        coloraxis: coloraxis.into(),
        selection: Default::default(),
        averaging: Default::default(),
        iteration: IterArgs { iteraxis: iteraxis.into(), ..Default::default() },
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

#[test]
fn binned_matches_in_memory() {
    let Ok(ms) = std::env::var("RUSTYMS_TEST_MS") else {
        eprintln!("skipping: set RUSTYMS_TEST_MS to the MS from tests/make_test_ms.py");
        return;
    };
    for (xaxis, coloraxis, iteraxis) in [("time", "", ""), ("chan", "corr", ""), ("uvdist", "", "scan")] {
        let req = request(&ms, xaxis, coloraxis, iteraxis);
        set_budget(None);
        let mem = Samples::load(&req, None).unwrap();
        set_budget(Some("0.001")); // 1 MB: too small for the samples
        let bin = Samples::load(&req, None).unwrap();
        set_budget(None);
        let case = format!("{xaxis}/{coloraxis}/{iteraxis}");
        assert!(!mem.binned() && bin.binned(), "{case}");
        assert_eq!((mem.len(), mem.xrange, mem.yrange), (bin.len(), bin.xrange, bin.yrange), "{case}");
        assert_eq!(mem.panels().len(), bin.panels().len(), "{case}");
        for (i, (a, b)) in mem.panels().iter().zip(bin.panels()).enumerate() {
            assert_eq!((a.key, a.len(), a.xrange, a.yrange), (b.key, b.len(), b.xrange, b.yrange), "{case} panel {i}");
        }

        // The whole panel from the grid (built in one pass, growing to fit
        // the data): same total, and no sample more than a pixel away from
        // where exact binning puts it. With this tiny budget the grid has
        // only 256 cells a side, and a thread's grid that had to grow can
        // have cells up to 4x coarser, so the pixels here are 6 cells wide.
        let (xr, yr) = mem.panel_ranges(0);
        let total = |g: &rustyms::color::Grid| g.counts.iter().map(|&c| c as u64).sum::<u64>();
        let (exact, grid) = (mem.bin(0, xr, yr, 40, 40), bin.bin(0, xr, yr, 40, 40));
        assert_eq!(total(&exact), total(&grid), "{case}");
        within_a_pixel(&exact, &grid, &case);

        // A view zoomed in on the middle of panel 0, re-read from the MS.
        let zoom = |r: (f64, f64)| (r.0 + 0.3 * (r.1 - r.0), r.0 + 0.6 * (r.1 - r.0));
        let view = BinView { x: zoom(xr), y: zoom(yr), w: 300, h: 200 };
        assert!(bin.needs_refine(0, view.x, view.y, view.w, view.h), "{case}");
        let exact = mem.bin(0, view.x, view.y, view.w, view.h);
        let refined = bin.refine(&[(0, view)], None, &|| false).unwrap().remove(0);
        assert!(total(&exact) > 0, "{case}: empty view");
        // Samples right on a pixel edge may land on either side (f32 offsets in memory).
        let moved: u64 = exact.counts.iter().zip(&refined.counts).map(|(&a, &b)| a.abs_diff(b) as u64).sum();
        assert!(moved * 1000 <= total(&exact), "{case}: {moved} of {} samples in other pixels", total(&exact));
        assert!(total(&exact).abs_diff(total(&refined)) * 1000 <= total(&exact), "{case}");

        // Re-reading kept the samples around that view: a smaller view
        // inside it bins from memory, exactly, without re-reading.
        let inner = |r: (f64, f64)| (r.0 + 0.2 * (r.1 - r.0), r.0 + 0.7 * (r.1 - r.0));
        let (x, y) = (inner(view.x), inner(view.y));
        assert!(!bin.needs_refine(0, x, y, 300, 200), "{case}: samples around the re-read view weren't kept");
        let (exact, kept) = (mem.bin(0, x, y, 300, 200), bin.bin(0, x, y, 300, 200));
        let moved: u64 = exact.counts.iter().zip(&kept.counts).map(|(&a, &b)| a.abs_diff(b) as u64).sum();
        assert!(moved * 1000 <= total(&exact), "{case}: {moved} of {} kept samples in other pixels", total(&exact));
    }
}

/// Check that `got` could be `exact` with samples moved by at most one pixel
/// in x and y: across each column (row) boundary, the cumulative counts
/// differ by no more than the samples in the two columns (rows) beside it.
fn within_a_pixel(exact: &rustyms::color::Grid, got: &rustyms::color::Grid, case: &str) {
    let marginals = |g: &rustyms::color::Grid| {
        let mut cols = vec![0i64; g.w];
        let mut rows = vec![0i64; g.h];
        for (i, &c) in g.counts.iter().enumerate() {
            cols[i % g.w] += c as i64;
            rows[i / g.w] += c as i64;
        }
        (cols, rows)
    };
    let ((ec, er), (gc, gr)) = (marginals(exact), marginals(got));
    for (name, e, g) in [("column", ec, gc), ("row", er, gr)] {
        let (mut ce, mut cg) = (0i64, 0i64);
        for i in 0..e.len() - 1 {
            ce += e[i];
            cg += g[i];
            assert!((ce - cg).abs() <= e[i] + e[i + 1], "{case}: samples moved more than a pixel across {name} {i}");
        }
    }
}
