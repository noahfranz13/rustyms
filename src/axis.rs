//! Plot axes, named and computed as in plotms.

use crate::datacol::DataColumn;
use crate::ms::MsMeta;
use anyhow::{Result, bail};
use rubbl_casatables::Complex;

const C_M_PER_S: f64 = 299_792_458.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Axis {
    // Metadata
    Scan,
    Field,
    Time,
    Interval,
    Spw,
    Chan,
    Freq,
    Corr,
    Ant1,
    Ant2,
    Baseline,
    Row,
    Observation,
    Intent,
    Feed1,
    Feed2,
    // Visibilities, weights and flags
    Amp,
    Phase,
    Real,
    Imag,
    Wt,
    WtAmp,
    WtSp,
    Sigma,
    SigmaSp,
    Flag,
    FlagRow,
    // Geometry
    UvDist,
    UvWave,
    U,
    V,
    W,
    UWave,
    VWave,
    WWave,
}

/// Canonical names of all supported axes, in menu order.
pub const AXIS_NAMES: [&str; 35] = [
    "time", "scan", "field", "spw", "chan", "freq", "corr", "ant1", "ant2", "baseline", "row", "interval",
    "observation", "intent", "feed1", "feed2", "amp", "phase", "real", "imag", "wt", "wtamp", "wtsp", "sigma",
    "sigmasp", "flag", "flagrow", "uvdist", "uvwave", "u", "v", "w", "uwave", "vwave", "wwave",
];

impl Axis {
    pub fn parse(s: &str) -> Result<Self> {
        use Axis::*;
        Ok(match s.trim().to_lowercase().as_str() {
            "scan" => Scan,
            "field" => Field,
            "time" => Time,
            "interval" | "timeint" | "timeinterval" | "time_interval" => Interval,
            "spw" => Spw,
            "chan" | "channel" => Chan,
            "freq" | "frequency" => Freq,
            "corr" | "correlation" => Corr,
            "ant1" | "antenna1" => Ant1,
            "ant2" | "antenna2" => Ant2,
            "baseline" => Baseline,
            "row" => Row,
            "observation" => Observation,
            "intent" => Intent,
            "feed1" => Feed1,
            "feed2" => Feed2,
            "amp" | "amplitude" => Amp,
            "phase" => Phase,
            "real" => Real,
            "imag" | "imaginary" => Imag,
            "wt" | "weight" => Wt,
            "wtamp" | "wt*amp" => WtAmp,
            "wtsp" | "weightspectrum" => WtSp,
            "sigma" => Sigma,
            "sigmasp" | "sigmaspectrum" => SigmaSp,
            "flag" => Flag,
            "flagrow" => FlagRow,
            "uvdist" => UvDist,
            "uvwave" | "uvdistl" | "uvdist_l" => UvWave,
            "u" => U,
            "v" => V,
            "w" => W,
            "uwave" => UWave,
            "vwave" => VWave,
            "wwave" => WWave,
            "vel" | "velocity" | "azimuth" | "elevation" | "hourang" | "hourangle" | "parang"
            | "parangle" | "parallacticangle" | "antenna" | "ant" | "ant-azimuth"
            | "ant-elevation" | "ant-ra" | "ant-dec" | "ant-parang" | "ant-parangle"
            | "ant-parallacticangle" | "radialvelocity" | "distance" | "rho" => {
                bail!("axis '{s}' is not supported yet")
            }
            "gainamp" | "gamp" | "gainphase" | "gphase" | "gainreal" | "greal" | "gainimag"
            | "gimag" | "delay" | "del" | "delayrate" | "rate" | "dispdelay" | "disp" | "swpower"
            | "swp" | "switchedpower" | "spgain" | "tsys" | "opacity" | "opac" | "snr" | "tec" => {
                bail!("axis '{s}' is for calibration tables, which are not supported yet")
            }
            _ => bail!("unknown axis '{s}'"),
        })
    }

    /// Whether this axis reads a visibility column (and so uses a datacolumn).
    pub fn uses_vis(self) -> bool {
        matches!(self, Axis::Amp | Axis::Phase | Axis::Real | Axis::Imag | Axis::WtAmp)
    }

    pub fn uses_uvw(self) -> bool {
        matches!(
            self,
            Axis::UvDist | Axis::UvWave | Axis::U | Axis::V | Axis::W | Axis::UWave | Axis::VWave | Axis::WWave
        )
    }

    pub fn uses_flag_values(self) -> bool {
        matches!(self, Axis::Flag | Axis::FlagRow)
    }

    /// Integer-valued axes get half-unit padding so edge values aren't on the frame.
    pub fn is_discrete(self) -> bool {
        use Axis::*;
        matches!(
            self,
            Scan | Field | Spw | Chan | Corr | Ant1 | Ant2 | Baseline | Row | Observation | Intent
                | Feed1 | Feed2 | Flag | FlagRow
        )
    }

    /// Axes with few distinct values, colored by category rather than on a
    /// continuous colormap. (Chan, Baseline and Row are discrete but can have
    /// thousands of values, so they get a colormap.)
    pub fn is_categorical(self) -> bool {
        self.is_discrete() && !matches!(self, Axis::Chan | Axis::Baseline | Axis::Row)
    }

    pub fn label(self, dc: DataColumn) -> String {
        use Axis::*;
        let base = match self {
            Scan => "Scan",
            Field => "Field",
            Time => "Time",
            Interval => "Interval (s)",
            Spw => "Spw",
            Chan => "Channel",
            Freq => "Frequency (GHz)",
            Corr => "Corr",
            Ant1 => "Antenna1",
            Ant2 => "Antenna2",
            Baseline => "Baseline",
            Row => "Row",
            Observation => "Observation",
            Intent => "Intent",
            Feed1 => "Feed1",
            Feed2 => "Feed2",
            Amp => "Amp",
            Phase => "Phase (deg)",
            Real => "Real",
            Imag => "Imag",
            Wt => "Wt",
            WtAmp => "Wt*Amp",
            WtSp => "WtSp",
            Sigma => "Sigma",
            SigmaSp => "SigmaSp",
            Flag => "Flag",
            FlagRow => "FlagRow",
            UvDist => "UVdist (m)",
            UvWave => "UVwave (λ)",
            U => "U (m)",
            V => "V (m)",
            W => "W (m)",
            UWave => "U (λ)",
            VWave => "V (λ)",
            WWave => "W (λ)",
        };
        let suffix = dc.label();
        if self.uses_vis() && !suffix.is_empty() {
            match base.split_once(' ') {
                Some((name, unit)) => format!("{name}:{suffix} {unit}"),
                None => format!("{base}:{suffix}"),
            }
        } else {
            base.to_string()
        }
    }
}

/// The cells of one main-table row that the current plot needs. Vectors for
/// columns that aren't needed (or don't exist) are left empty.
#[derive(Default)]
pub struct RowData {
    pub r: usize,
    pub spw: usize,
    pub ncorr: usize,
    /// Visibilities indexed by `Column as usize`; flat [chan][corr] order.
    pub vis: [Vec<Complex<f32>>; 3],
    pub flag: Vec<bool>,
    pub weight: Vec<f32>,
    pub sigma: Vec<f32>,
    pub wtsp: Vec<f32>,
    pub sigmasp: Vec<f32>,
    pub uvw: [f64; 3],
}

impl Axis {
    /// The value of an axis that depends only on the row (the same for all
    /// its samples), from the metadata; None for other axes.
    pub fn row_value(self, ms: &MsMeta, r: usize) -> Option<f64> {
        use Axis::*;
        match self {
            Scan | Field | Time | Interval | Spw | Ant1 | Ant2 | Baseline | Row | Observation | Intent | Feed1 | Feed2
            | FlagRow => {
                let row = RowData { r, spw: ms.spw_of_row(r), ..Default::default() };
                Some(value(self, DataColumn::Single(crate::datacol::Column::Data), ms, &row, 0, 0))
            }
            _ => None,
        }
    }
}

#[inline]
fn amp(c: Complex<f32>) -> f64 {
    ((c.re * c.re + c.im * c.im) as f64).sqrt()
}

/// Value of `axis` for one sample (row, channel, correlation).
#[inline]
pub fn value(axis: Axis, dc: DataColumn, ms: &MsMeta, row: &RowData, chan: usize, corr: usize) -> f64 {
    use Axis::*;
    let r = row.r;
    let i = chan * row.ncorr + corr;
    let wavelengths = |m: f64| m * ms.spw_freqs[row.spw][chan] / C_M_PER_S;
    let uvdist = || (row.uvw[0] * row.uvw[0] + row.uvw[1] * row.uvw[1]).sqrt();
    match axis {
        Scan => ms.scan[r] as f64,
        Field => ms.field[r] as f64,
        Time => ms.time[r],
        Interval => ms.interval[r],
        Spw => row.spw as f64,
        Chan => chan as f64,
        Freq => ms.spw_freqs[row.spw][chan] / 1e9,
        Corr => ms.pol_corr_types[ms.pol_of_row(r)][corr] as f64,
        Ant1 => ms.ant1[r] as f64,
        Ant2 => ms.ant2[r] as f64,
        Baseline => {
            let (n, a1, a2) = (ms.nant() as i64, ms.ant1[r] as i64, ms.ant2[r] as i64);
            ((n + 1) * a1 - a1 * (a1 + 1) / 2 + a2) as f64
        }
        Row => r as f64,
        Observation => ms.obs[r] as f64,
        Intent => ms.state[r] as f64,
        Feed1 => ms.feed1[r] as f64,
        Feed2 => ms.feed2[r] as f64,
        Amp => dc.eval(&row.vis, i, amp),
        Phase => dc.eval(&row.vis, i, |c| (c.im as f64).atan2(c.re as f64).to_degrees()),
        Real => dc.eval(&row.vis, i, |c| c.re as f64),
        Imag => dc.eval(&row.vis, i, |c| c.im as f64),
        Wt => row.weight[corr] as f64,
        WtAmp => row.weight[corr] as f64 * dc.eval(&row.vis, i, amp),
        WtSp => match row.wtsp.is_empty() {
            true => row.weight[corr] as f64,
            false => row.wtsp[i] as f64,
        },
        Sigma => row.sigma[corr] as f64,
        SigmaSp => match row.sigmasp.is_empty() {
            true => row.sigma[corr] as f64,
            false => row.sigmasp[i] as f64,
        },
        Flag => (row.flag[i] || ms.flag_row[r]) as u8 as f64,
        FlagRow => ms.flag_row[r] as u8 as f64,
        UvDist => uvdist(),
        UvWave => wavelengths(uvdist()),
        U => row.uvw[0],
        V => row.uvw[1],
        W => row.uvw[2],
        UWave => wavelengths(row.uvw[0]),
        VWave => wavelengths(row.uvw[1]),
        WWave => wavelengths(row.uvw[2]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases() {
        assert_eq!(Axis::parse("UVdist_L").unwrap(), Axis::UvWave);
        assert_eq!(Axis::parse("wt*amp").unwrap(), Axis::WtAmp);
        assert!(Axis::parse("parang").unwrap_err().to_string().contains("not supported"));
        assert!(Axis::parse("bogus").is_err());
        for name in AXIS_NAMES {
            assert!(Axis::parse(name).is_ok(), "{name}");
        }
    }

    #[test]
    fn labels() {
        let corr = DataColumn::parse("corrected").unwrap();
        assert_eq!(Axis::Amp.label(corr), "Amp:corrected");
        assert_eq!(Axis::Phase.label(corr), "Phase:corrected (deg)");
        assert_eq!(Axis::UvDist.label(corr), "UVdist (m)");
    }
}
