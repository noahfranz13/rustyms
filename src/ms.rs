//! Measurement Set metadata: main-table scalar columns and the subtables
//! needed to interpret each row (spectral windows, polarizations, names).

use anyhow::{Context, Result};
use rubbl_casatables::{Table, TableOpenMode};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// The most recently loaded MS's metadata, reused while its files are unchanged.
static CACHE: Mutex<Option<(PathBuf, Fingerprint, Arc<MsMeta>)>> = Mutex::new(None);

/// Latest modification time and total size of an MS's files (the main
/// table's and its subtables'), to tell whether it changed since it was read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fingerprint(SystemTime, u64);

impl Default for Fingerprint {
    fn default() -> Self {
        Fingerprint(SystemTime::UNIX_EPOCH, 0)
    }
}

pub fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let mut fp = Fingerprint(SystemTime::UNIX_EPOCH, 0);
    let mut add = |m: &std::fs::Metadata| {
        fp.0 = fp.0.max(m.modified().unwrap_or(SystemTime::UNIX_EPOCH));
        fp.1 += m.len();
    };
    for entry in std::fs::read_dir(path).ok()?.flatten() {
        let meta = entry.metadata().ok()?;
        add(&meta);
        if meta.is_dir() {
            for sub in std::fs::read_dir(entry.path()).ok()?.flatten() {
                add(&sub.metadata().ok()?);
            }
        }
    }
    Some(fp)
}

#[derive(Default)]
pub struct MsMeta {
    pub nrow: usize,
    pub columns: HashSet<String>,

    // Main-table scalar columns, one entry per row.
    pub time: Vec<f64>,
    pub interval: Vec<f64>,
    pub scan: Vec<i32>,
    pub field: Vec<i32>,
    pub ddid: Vec<i32>,
    pub ant1: Vec<i32>,
    pub ant2: Vec<i32>,
    pub array: Vec<i32>,
    pub obs: Vec<i32>,
    pub state: Vec<i32>,
    pub feed1: Vec<i32>,
    pub feed2: Vec<i32>,
    pub flag_row: Vec<bool>,

    // Subtables, indexed by their row number (= the ID used in the main table).
    pub dd_spw: Vec<i32>,
    pub dd_pol: Vec<i32>,
    pub spw_freqs: Vec<Vec<f64>>, // Hz
    pub spw_ref_freq: Vec<f64>,   // Hz
    pub spw_names: Vec<String>,
    pub pol_corr_types: Vec<Vec<i32>>,
    pub ant_names: Vec<String>,
    pub field_names: Vec<String>,
    pub state_modes: Vec<String>,
}

impl MsMeta {
    /// The metadata of the MS at `path`, reusing the last one loaded if it's
    /// the same MS and its files haven't changed since.
    pub fn load_cached(path: &Path) -> Result<Arc<Self>> {
        let fp = fingerprint(path);
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(fp), Some((p, f, meta))) = (fp, cache.as_ref())
            && p == path
            && *f == fp
        {
            return Ok(meta.clone());
        }
        // Free the old one before loading (it can be gigabytes).
        *cache = None;
        let meta = Arc::new(Self::load(path)?);
        if let Some(fp) = fp {
            *cache = Some((path.to_path_buf(), fp, meta.clone()));
        }
        Ok(meta)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let mut t = Table::open(path, TableOpenMode::Read)
            .with_context(|| format!("opening {}", path.display()))?;
        let columns: HashSet<String> = t.column_names()?.into_iter().collect();

        let mut dd = subtable(path, "DATA_DESCRIPTION")?;
        let mut spw = subtable(path, "SPECTRAL_WINDOW")?;
        let mut pol = subtable(path, "POLARIZATION")?;
        let mut ant = subtable(path, "ANTENNA")?;
        let mut fld = subtable(path, "FIELD")?;
        // STATE is optional and may be empty.
        let state_modes = match subtable(path, "STATE") {
            Ok(mut s) if s.n_rows() > 0 => s.get_col_as_vec("OBS_MODE")?,
            _ => Vec::new(),
        };

        let spw_freqs = (0..spw.n_rows())
            .map(|r| spw.get_cell_as_vec::<f64>("CHAN_FREQ", r))
            .collect::<Result<_, _>>()?;
        let pol_corr_types = (0..pol.n_rows())
            .map(|r| pol.get_cell_as_vec::<i32>("CORR_TYPE", r))
            .collect::<Result<_, _>>()?;

        Ok(MsMeta {
            nrow: t.n_rows() as usize,
            time: t.get_col_as_vec("TIME")?,
            interval: t.get_col_as_vec("INTERVAL")?,
            scan: t.get_col_as_vec("SCAN_NUMBER")?,
            field: t.get_col_as_vec("FIELD_ID")?,
            ddid: t.get_col_as_vec("DATA_DESC_ID")?,
            ant1: t.get_col_as_vec("ANTENNA1")?,
            ant2: t.get_col_as_vec("ANTENNA2")?,
            array: t.get_col_as_vec("ARRAY_ID")?,
            obs: t.get_col_as_vec("OBSERVATION_ID")?,
            state: t.get_col_as_vec("STATE_ID")?,
            feed1: t.get_col_as_vec("FEED1")?,
            feed2: t.get_col_as_vec("FEED2")?,
            flag_row: t.get_col_as_vec("FLAG_ROW")?,
            columns,
            dd_spw: dd.get_col_as_vec("SPECTRAL_WINDOW_ID")?,
            dd_pol: dd.get_col_as_vec("POLARIZATION_ID")?,
            spw_freqs,
            spw_ref_freq: spw.get_col_as_vec("REF_FREQUENCY")?,
            spw_names: spw.get_col_as_vec("NAME")?,
            pol_corr_types,
            ant_names: ant.get_col_as_vec("NAME")?,
            field_names: fld.get_col_as_vec("NAME")?,
            state_modes,
        })
    }

    pub fn has_column(&self, name: &str) -> bool {
        self.columns.contains(name)
    }

    pub fn nant(&self) -> usize {
        self.ant_names.len()
    }

    /// Spectral window ID for a main-table row.
    pub fn spw_of_row(&self, r: usize) -> usize {
        self.dd_spw[self.ddid[r] as usize] as usize
    }

    /// Polarization setup ID for a main-table row.
    pub fn pol_of_row(&self, r: usize) -> usize {
        self.dd_pol[self.ddid[r] as usize] as usize
    }
}

fn subtable(ms: &Path, name: &str) -> Result<Table> {
    Table::open(ms.join(name), TableOpenMode::Read).with_context(|| format!("opening {name} subtable"))
}

/// Name of a CASA Stokes/correlation type code (casacore Stokes::StokesTypes).
pub fn corr_name(code: i32) -> &'static str {
    match code {
        1 => "I",
        2 => "Q",
        3 => "U",
        4 => "V",
        5 => "RR",
        6 => "RL",
        7 => "LR",
        8 => "LL",
        9 => "XX",
        10 => "XY",
        11 => "YX",
        12 => "YY",
        _ => "?",
    }
}

/// Format MJD seconds as (YYYY/MM/DD, HH:MM:SS.s).
pub fn mjd_sec_to_date_time(t: f64) -> (String, String) {
    let days = (t / 86400.0).floor();
    let sod = t - days * 86400.0;
    let (y, m, d) = civil_from_days(days as i64 - 40587); // 40587 = MJD of 1970-01-01
    let (h, mi, s) = ((sod / 3600.0) as u32, ((sod % 3600.0) / 60.0) as u32, sod % 60.0);
    (format!("{y:04}/{m:02}/{d:02}"), format!("{h:02}:{mi:02}:{s:04.1}"))
}

/// MJD seconds at 00:00 UTC on the given civil date.
pub fn date_to_mjd_sec(y: i64, m: u32, d: u32) -> f64 {
    (days_from_civil(y, m, d) + 40587) as f64 * 86400.0
}

// Howard Hinnant's civil-calendar algorithms, relative to 1970-01-01.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_roundtrip() {
        // 2026-01-01 is MJD 61041.
        assert_eq!(date_to_mjd_sec(2026, 1, 1), 61041.0 * 86400.0);
        let (d, t) = mjd_sec_to_date_time(61041.0 * 86400.0 + 3723.5);
        assert_eq!((d.as_str(), t.as_str()), ("2026/01/01", "01:02:03.5"));
    }
}
