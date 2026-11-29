//! Iterating plots over an axis (plotms `iteraxis`): one panel per value.

use crate::ms::{MsMeta, corr_name, mjd_sec_to_date_time};
use anyhow::{Result, bail};

/// Iteration and grid layout options, mirroring plotms.
#[derive(Clone, Debug, PartialEq)]
pub struct IterArgs {
    /// "" or "none" for no iteration; otherwise one of [`ITERAXIS_NAMES`].
    pub iteraxis: String,
    pub gridrows: usize,
    pub gridcols: usize,
    /// Give every panel the same x (y) range.
    pub xselfscale: bool,
    pub yselfscale: bool,
    /// Show the x axis only on the bottom panel of each column (y axis only on
    /// the left panel of each row). Requires the matching selfscale.
    pub xsharedaxis: bool,
    pub ysharedaxis: bool,
}

impl Default for IterArgs {
    fn default() -> Self {
        IterArgs {
            iteraxis: String::new(),
            gridrows: 1,
            gridcols: 1,
            xselfscale: false,
            yselfscale: false,
            xsharedaxis: false,
            ysharedaxis: false,
        }
    }
}

pub const ITERAXIS_NAMES: [&str; 7] = ["scan", "field", "spw", "baseline", "antenna", "time", "corr"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IterAxis {
    Scan,
    Field,
    Spw,
    Baseline,
    Antenna,
    Time,
    Corr,
}

impl IterAxis {
    pub fn parse(s: &str) -> Result<Option<Self>> {
        use IterAxis::*;
        Ok(Some(match s.trim().to_lowercase().as_str() {
            "" | "none" => return Ok(None),
            "scan" => Scan,
            "field" => Field,
            "spw" => Spw,
            "baseline" => Baseline,
            "antenna" | "ant" => Antenna,
            "time" => Time,
            "corr" | "correlation" => Corr,
            other => bail!("unknown iteraxis '{other}' (choices: {})", ITERAXIS_NAMES.join(", ")),
        }))
    }

    /// Iteration key(s) of a sample. Antenna iteration puts a baseline in
    /// both of its antennas' panels, so it can return a second key.
    #[allow(clippy::too_many_arguments)]
    pub fn keys(self, nant: usize, scan: i32, field: i32, spw: usize, a1: i32, a2: i32, time: f64, corr_type: i32) -> (i64, Option<i64>) {
        match self {
            IterAxis::Scan => (scan as i64, None),
            IterAxis::Field => (field as i64, None),
            IterAxis::Spw => (spw as i64, None),
            IterAxis::Baseline => (a1 as i64 * nant as i64 + a2 as i64, None),
            IterAxis::Antenna => (a1 as i64, (a2 != a1).then_some(a2 as i64)),
            IterAxis::Time => ((time * 1000.0).round() as i64, None), // milliseconds
            IterAxis::Corr => (corr_type as i64, None),
        }
    }

    /// Panel label for a key, e.g. "Scan: 3" or "Baseline: W08-N08".
    pub fn label(self, key: i64, ms: &MsMeta) -> String {
        let name = |names: &[String], id: i64| match names.get(id as usize) {
            Some(n) if !n.is_empty() => n.clone(),
            _ => id.to_string(),
        };
        match self {
            IterAxis::Scan => format!("Scan: {key}"),
            IterAxis::Field => format!("Field: {}", name(&ms.field_names, key)),
            IterAxis::Spw => format!("Spw: {key}"),
            IterAxis::Baseline => {
                let n = ms.nant().max(1) as i64;
                format!("Baseline: {}-{}", name(&ms.ant_names, key / n), name(&ms.ant_names, key % n))
            }
            IterAxis::Antenna => format!("Antenna: {}", name(&ms.ant_names, key)),
            IterAxis::Time => format!("Time: {}", mjd_sec_to_date_time(key as f64 / 1000.0).1),
            IterAxis::Corr => format!("Corr: {}", corr_name(key as i32)),
        }
    }
}

/// Panels per page and which axes each panel shows.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub rows: usize,
    pub cols: usize,
    pub xshared: bool,
    pub yshared: bool,
}

impl Layout {
    /// The layout for `args`, with warnings for shared-axis settings that
    /// can't apply (plotms ignores them the same way).
    pub fn new(args: &IterArgs, iterating: bool, warnings: &mut Vec<String>) -> Self {
        if !iterating {
            return Layout { rows: 1, cols: 1, xshared: false, yshared: false };
        }
        let (rows, cols) = (args.gridrows.max(1), args.gridcols.max(1));
        let mut shared = |on: bool, selfscale: bool, single: bool, axis: &str, dim: &str| {
            if on && !selfscale {
                warnings.push(format!("{axis}sharedaxis needs {axis}selfscale; ignoring it"));
                false
            } else if on && single {
                warnings.push(format!("{axis}sharedaxis is ignored when {dim} is 1"));
                false
            } else {
                on
            }
        };
        let xshared = shared(args.xsharedaxis, args.xselfscale, rows == 1, "x", "gridrows");
        let yshared = shared(args.ysharedaxis, args.yselfscale, cols == 1, "y", "gridcols");
        Layout { rows, cols, xshared, yshared }
    }

    pub fn per_page(&self) -> usize {
        self.rows * self.cols
    }

    /// Whether panel `slot` of a page holding `count` panels shows its x and
    /// y axes: shared axes are drawn only on the bottom panel of each column
    /// and the left panel of each row.
    pub fn shows_axes(&self, slot: usize, count: usize) -> (bool, bool) {
        let bottom = slot + self.cols >= count;
        let left = slot.is_multiple_of(self.cols);
        (!self.xshared || bottom, !self.yshared || left)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_layout() {
        assert_eq!(IterAxis::Antenna.keys(27, 1, 0, 0, 3, 5, 0.0, 5), (3, Some(5)));
        assert_eq!(IterAxis::Antenna.keys(27, 1, 0, 0, 3, 3, 0.0, 5), (3, None));
        assert_eq!(IterAxis::Baseline.keys(27, 1, 0, 0, 3, 5, 0.0, 5), (3 * 27 + 5, None));
        assert!(IterAxis::parse("bogus").is_err());
        assert_eq!(IterAxis::parse("").unwrap(), None);

        let args = IterArgs { gridrows: 2, gridcols: 3, xselfscale: true, yselfscale: true, xsharedaxis: true, ysharedaxis: true, ..Default::default() };
        let l = Layout::new(&args, true, &mut Vec::new());
        // 5 panels on a 2x3 page: slot 2 has nothing below it, slot 1 does.
        assert_eq!(l.shows_axes(1, 5), (false, false));
        assert_eq!(l.shows_axes(2, 5), (true, false));
        assert_eq!(l.shows_axes(3, 5), (true, true));

        let mut w = Vec::new();
        let l = Layout::new(&IterArgs { gridrows: 2, xsharedaxis: true, ..Default::default() }, true, &mut w);
        assert!(!l.xshared && w.len() == 1);
    }
}
