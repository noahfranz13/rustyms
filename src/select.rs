//! Data selection, following the CASA MSSelection syntax for the common cases.
//!
//! Supported per parameter (all comma-separated lists; `!` negates an item):
//! - field, scan, observation, array: IDs, `a~b`, `<n`, `>n`, `*`, names/globs (field)
//! - spw: `id[:chans]` with chans `a~b[^step]` joined by `;`, e.g. `0:10~20;30~40,1`
//! - antenna, feed: `L`, `L1&L2`, `L&`, `L1&&L2`, `L&&&`, items joined by `;`
//! - correlation: names such as `RR,LL` or `XY`
//! - intent: STATE IDs or globs matched against OBS_MODE, e.g. `*PHASE*`
//! - timerange: `T1~T2`, `>T`, `<T`, `T+dT`, `T`, with T as `YYYY/MM/DD/hh:mm:ss`,
//!   `YYYY/MM/DD` or `hh:mm:ss` (date taken from the start of the MS)
//! - uvrange: `a~b`, `<a`, `>a` in m (default), km, lambda, klambda or Mlambda
//!
//! Not supported yet: frequency-based spw selection, TaQL (`msselect`).
//! Unlike casacore, `!` negation also works for field, scan, observation and array.

use crate::ms::{MsMeta, date_to_mjd_sec};
use anyhow::{Context, Result, bail};

const C_M_PER_S: f64 = 299_792_458.0;

#[derive(Clone, Default, Debug, PartialEq)]
pub struct SelectionArgs {
    pub field: String,
    pub spw: String,
    pub timerange: String,
    pub uvrange: String,
    pub antenna: String,
    pub scan: String,
    pub correlation: String,
    pub array: String,
    pub observation: String,
    pub intent: String,
    pub feed: String,
}

/// A compiled selection. `None` means "no selection" for that parameter.
pub struct Selection {
    field: Option<IdSet>,
    scan: Option<IdSet>,
    array: Option<IdSet>,
    observation: Option<IdSet>,
    intent: Option<Vec<bool>>,
    baselines: Option<PairMatrix>,
    feeds: Option<PairMatrix>,
    time: Option<Vec<TimeSel>>,
    uv: Option<Vec<UvRange>>,
    /// Per DATA_DESC_ID: selected channel and correlation indices (empty = deselected).
    pub chans: Vec<Vec<usize>>,
    pub corrs: Vec<Vec<usize>>,
}

impl Selection {
    pub fn new(a: &SelectionArgs, ms: &MsMeta) -> Result<Self> {
        let opt = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_string());
        let ctx = |p: &'static str| move || format!("parsing {p} selection");

        let field = opt(&a.field).map(|s| IdSet::parse(&s, &ms.field_names)).transpose().with_context(ctx("field"))?;
        let scan = opt(&a.scan).map(|s| IdSet::parse(&s, &[])).transpose().with_context(ctx("scan"))?;
        let array = opt(&a.array).map(|s| IdSet::parse(&s, &[])).transpose().with_context(ctx("array"))?;
        let observation =
            opt(&a.observation).map(|s| IdSet::parse(&s, &[])).transpose().with_context(ctx("observation"))?;
        let intent = opt(&a.intent).map(|s| parse_intent(&s, &ms.state_modes)).transpose().with_context(ctx("intent"))?;
        let baselines = opt(&a.antenna)
            .map(|s| PairMatrix::parse(&s, &ms.ant_names, ms.nant(), false))
            .transpose()
            .with_context(ctx("antenna"))?;
        let nfeed = ms.feed1.iter().chain(&ms.feed2).copied().max().unwrap_or(0).max(0) as usize + 1;
        let feeds = opt(&a.feed).map(|s| PairMatrix::parse(&s, &[], nfeed, true)).transpose().with_context(ctx("feed"))?;
        let t0 = ms.time.iter().copied().fold(f64::INFINITY, f64::min);
        let time = opt(&a.timerange).map(|s| parse_timerange(&s, t0)).transpose().with_context(ctx("timerange"))?;
        let uv = opt(&a.uvrange).map(|s| parse_uvrange(&s)).transpose().with_context(ctx("uvrange"))?;

        let spw_chans = parse_spw(&a.spw, ms).with_context(ctx("spw"))?;
        let pol_corrs = parse_correlation(&a.correlation, ms).with_context(ctx("correlation"))?;
        let ndd = ms.dd_spw.len();
        let chans = (0..ndd).map(|d| spw_chans[ms.dd_spw[d] as usize].clone()).collect();
        let corrs = (0..ndd).map(|d| pol_corrs[ms.dd_pol[d] as usize].clone()).collect();

        Ok(Selection { field, scan, array, observation, intent, baselines, feeds, time, uv, chans, corrs })
    }

    pub fn needs_uvw(&self) -> bool {
        self.uv.is_some()
    }

    /// Row-level checks that only need the main-table scalar columns.
    pub fn row_selected(&self, ms: &MsMeta, r: usize) -> bool {
        let dd = ms.ddid[r] as usize;
        if self.chans[dd].is_empty() || self.corrs[dd].is_empty() {
            return false;
        }
        let ok = |s: &Option<IdSet>, v: i32| s.as_ref().is_none_or(|s| s.contains(v as i64));
        ok(&self.field, ms.field[r])
            && ok(&self.scan, ms.scan[r])
            && ok(&self.array, ms.array[r])
            && ok(&self.observation, ms.obs[r])
            && self.intent.as_ref().is_none_or(|m| m.get(ms.state[r] as usize).copied().unwrap_or(false))
            && self.baselines.as_ref().is_none_or(|m| m.get(ms.ant1[r], ms.ant2[r]))
            && self.feeds.as_ref().is_none_or(|m| m.get(ms.feed1[r], ms.feed2[r]))
            && self.time.as_ref().is_none_or(|ts| ts.iter().any(|t| t.contains(ms.time[r], ms.interval[r])))
    }

    /// uv-range check, which needs the row's UVW.
    pub fn uv_selected(&self, ms: &MsMeta, r: usize, uvw: &[f64; 3]) -> bool {
        let Some(ranges) = &self.uv else { return true };
        let uvdist = (uvw[0] * uvw[0] + uvw[1] * uvw[1]).sqrt();
        let lambda = C_M_PER_S / ms.spw_ref_freq[ms.spw_of_row(r)];
        ranges.iter().any(|u| {
            let d = if u.wavelengths { uvdist / lambda } else { uvdist };
            d >= u.lo && d <= u.hi
        })
    }
}

/// Inclusive integer ranges to include (None = everything) and exclude.
#[derive(Debug)]
struct IdSet {
    include: Option<Vec<(i64, i64)>>,
    exclude: Vec<(i64, i64)>,
}

impl IdSet {
    /// Parse `1,3~5,<10,>20,!4,name*`. Names/globs are looked up in `names`.
    fn parse(s: &str, names: &[String]) -> Result<Self> {
        let mut include = Vec::new();
        let mut exclude = Vec::new();
        for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let (neg, tok) = match tok.strip_prefix('!') {
                Some(t) => (true, t.trim()),
                None => (false, tok),
            };
            let ranges = parse_id_token(tok, names)?;
            if neg { exclude.extend(ranges) } else { include.extend(ranges) }
        }
        let include = (!include.is_empty()).then_some(include);
        Ok(IdSet { include, exclude })
    }

    fn contains(&self, v: i64) -> bool {
        let hit = |rs: &[(i64, i64)]| rs.iter().any(|&(a, b)| v >= a && v <= b);
        self.include.as_deref().is_none_or(hit) && !hit(&self.exclude)
    }

    /// IDs in 0..n that are selected.
    fn ids_below(&self, n: usize) -> Vec<usize> {
        (0..n).filter(|&i| self.contains(i as i64)).collect()
    }
}

fn parse_id_token(tok: &str, names: &[String]) -> Result<Vec<(i64, i64)>> {
    let int = |s: &str| s.trim().parse::<i64>();
    if tok == "*" {
        return Ok(vec![(i64::MIN, i64::MAX)]);
    }
    if let Some(n) = tok.strip_prefix('<') {
        return Ok(vec![(i64::MIN, int(n).with_context(|| format!("bad ID '{n}'"))? - 1)]);
    }
    if let Some(n) = tok.strip_prefix('>') {
        return Ok(vec![(int(n).with_context(|| format!("bad ID '{n}'"))? + 1, i64::MAX)]);
    }
    if let Some((a, b)) = tok.split_once('~')
        && let (Ok(a), Ok(b)) = (int(a), int(b))
    {
        return Ok(vec![(a, b)]);
    }
    if let Ok(n) = int(tok) {
        return Ok(vec![(n, n)]);
    }
    let hits: Vec<_> = (0..names.len()).filter(|&i| glob(tok, &names[i])).map(|i| (i as i64, i as i64)).collect();
    if hits.is_empty() {
        bail!("'{tok}' matches no ID or name");
    }
    Ok(hits)
}

/// Symmetric selection matrix over pairs (antenna baselines or feed pairs).
struct PairMatrix {
    n: usize,
    m: Vec<bool>,
}

impl PairMatrix {
    /// Parse antenna-style baseline syntax, items separated by `;`:
    /// `L` (all pairs with a member of L), `L1&L2` (cross pairs between),
    /// `L&` (cross pairs within L), `L1&&L2` / `L&&` (also autos), `L&&&` (autos only).
    /// `bare_autos`: whether a bare `L` includes autos (casacore: no for
    /// antennas, yes for feeds).
    fn parse(s: &str, names: &[String], n: usize, bare_autos: bool) -> Result<Self> {
        let mut m = vec![false; n * n];
        let mut any_positive = false;
        let mut excluded = Vec::new();
        for item in s.split(';').map(str::trim).filter(|t| !t.is_empty()) {
            let (neg, item) = match item.strip_prefix('!') {
                Some(t) => (true, t.trim()),
                None => (false, item),
            };
            let list = |l: &str| -> Result<Vec<usize>> { Ok(IdSet::parse(l, names)?.ids_below(n)) };
            let mut pairs = Vec::new();
            if let Some(l) = item.strip_suffix("&&&") {
                pairs.extend(list(l)?.into_iter().map(|a| (a, a)));
            } else {
                let (l1, l2, autos) = match item.split_once("&&") {
                    Some((a, b)) => (a, Some(b), true),
                    None => match item.split_once('&') {
                        Some((a, b)) => (a, Some(b), false),
                        None => (item, None, bare_autos),
                    },
                };
                let a = list(l1)?;
                // `L` alone pairs L with everything; `L&` / `L&&` pair L with itself.
                let b = match l2 {
                    None => (0..n).collect(),
                    Some(l2) if l2.trim().is_empty() => a.clone(),
                    Some(l2) => list(l2)?,
                };
                for &i in &a {
                    for &j in &b {
                        if autos || i != j {
                            pairs.push((i, j));
                        }
                    }
                }
            }
            if neg {
                excluded.extend(pairs);
            } else {
                any_positive = true;
                for (i, j) in pairs {
                    m[i * n + j] = true;
                    m[j * n + i] = true;
                }
            }
        }
        if !any_positive {
            m.fill(true);
        }
        for (i, j) in excluded {
            m[i * n + j] = false;
            m[j * n + i] = false;
        }
        Ok(PairMatrix { n, m })
    }

    fn get(&self, a: i32, b: i32) -> bool {
        let (a, b) = (a as usize, b as usize);
        a < self.n && b < self.n && self.m[a * self.n + b]
    }
}

/// Per spw: selected channel indices (empty = spw not selected).
fn parse_spw(s: &str, ms: &MsMeta) -> Result<Vec<Vec<usize>>> {
    let nspw = ms.spw_freqs.len();
    let all = |w: usize| (0..ms.spw_freqs[w].len()).collect::<Vec<_>>();
    if s.trim().is_empty() {
        return Ok((0..nspw).map(all).collect());
    }
    if s.to_lowercase().contains("hz") {
        bail!("frequency-based spw selection is not supported yet");
    }
    let mut masks: Vec<Vec<bool>> = (0..nspw).map(|w| vec![false; ms.spw_freqs[w].len()]).collect();
    let mut any_positive = false;
    let mut excluded = Vec::new();
    for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let (neg, tok) = match tok.strip_prefix('!') {
            Some(t) => (true, t.trim()),
            None => (false, tok),
        };
        let (spwpart, chanpart) = match tok.split_once(':') {
            Some((a, b)) => (a.trim(), Some(b)),
            None => (tok, None),
        };
        let spws = if spwpart.is_empty() { (0..nspw).collect() } else { IdSet::parse(spwpart, &ms.spw_names)?.ids_below(nspw) };
        if spws.is_empty() {
            bail!("'{spwpart}' matches no spectral window");
        }
        if neg {
            excluded.extend(spws);
            continue;
        }
        any_positive = true;
        for w in spws {
            let nchan = masks[w].len();
            match chanpart {
                None => masks[w].fill(true),
                Some(c) => {
                    for ch in parse_chans(c, nchan)? {
                        masks[w][ch] = true;
                    }
                }
            }
        }
    }
    if !any_positive {
        masks.iter_mut().for_each(|m| m.fill(true));
    }
    for w in excluded {
        masks[w].fill(false);
    }
    Ok(masks.into_iter().map(|m| (0..m.len()).filter(|&i| m[i]).collect()).collect())
}

/// Channel spec like `10~20^2;30;<5;>60` -> channel indices below `nchan`.
fn parse_chans(s: &str, nchan: usize) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    let last = nchan as i64 - 1;
    for tok in s.split(';').map(str::trim).filter(|t| !t.is_empty()) {
        let (range, step) = match tok.split_once('^') {
            Some((r, st)) => (r, st.trim().parse::<usize>().with_context(|| format!("bad channel step '{st}'"))?),
            None => (tok, 1),
        };
        let (a, b) = match parse_id_token(range, &[])?.as_slice() {
            [(a, b)] => (*a.max(&0), *b.min(&last)),
            _ => bail!("bad channel range '{range}'"),
        };
        if a > b {
            bail!("channel range '{tok}' selects no channels (spw has {nchan})");
        }
        out.extend((a as usize..=b as usize).step_by(step.max(1)));
    }
    Ok(out)
}

/// Per polarization setup: selected correlation indices.
fn parse_correlation(s: &str, ms: &MsMeta) -> Result<Vec<Vec<usize>>> {
    let all = |p: usize| (0..ms.pol_corr_types[p].len()).collect::<Vec<_>>();
    if s.trim().is_empty() {
        return Ok((0..ms.pol_corr_types.len()).map(all).collect());
    }
    let wanted: Vec<String> = s.split(',').map(|t| t.trim().to_uppercase()).filter(|t| !t.is_empty()).collect();
    for w in &wanted {
        if !(1..=12).any(|c| crate::ms::corr_name(c) == w) {
            bail!("unknown correlation '{w}'");
        }
    }
    let out: Vec<Vec<usize>> = ms
        .pol_corr_types
        .iter()
        .map(|types| (0..types.len()).filter(|&i| wanted.iter().any(|w| w == crate::ms::corr_name(types[i]))).collect())
        .collect();
    if out.iter().all(Vec::is_empty) {
        bail!("no correlations in this MS match '{s}'");
    }
    Ok(out)
}

/// Selected STATE IDs, from IDs or globs over OBS_MODE.
fn parse_intent(s: &str, modes: &[String]) -> Result<Vec<bool>> {
    let mut m = vec![false; modes.len()];
    for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let hits: Vec<usize> = match tok.parse::<usize>() {
            Ok(id) if id < modes.len() => vec![id],
            Ok(id) => bail!("STATE ID {id} does not exist"),
            Err(_) => (0..modes.len()).filter(|&i| glob(tok, &modes[i])).collect(),
        };
        if hits.is_empty() {
            bail!("intent '{tok}' matches no OBS_MODE");
        }
        hits.into_iter().for_each(|i| m[i] = true);
    }
    Ok(m)
}

#[derive(Debug)]
enum TimeSel {
    Range(f64, f64),
    /// A single time: selects the integration that contains it.
    Instant(f64),
}

impl TimeSel {
    fn contains(&self, t: f64, interval: f64) -> bool {
        match *self {
            TimeSel::Range(a, b) => t >= a && t <= b,
            TimeSel::Instant(x) => (t - x).abs() <= interval / 2.0,
        }
    }
}

fn parse_timerange(s: &str, t0: f64) -> Result<Vec<TimeSel>> {
    let day0 = (t0 / 86400.0).floor() * 86400.0;
    let mut out = Vec::new();
    for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        out.push(if let Some(x) = tok.strip_prefix('>') {
            TimeSel::Range(parse_time(x, day0)?, f64::INFINITY)
        } else if let Some(x) = tok.strip_prefix('<') {
            TimeSel::Range(f64::NEG_INFINITY, parse_time(x, day0)?)
        } else if let Some((a, b)) = tok.split_once('~') {
            TimeSel::Range(parse_time(a, day0)?, parse_time(b, day0)?)
        } else if let Some((a, d)) = tok.split_once('+') {
            let a = parse_time(a, day0)?;
            TimeSel::Range(a, a + parse_duration(d)?)
        } else {
            TimeSel::Instant(parse_time(tok, day0)?)
        });
    }
    Ok(out)
}

/// `YYYY/MM/DD/hh:mm:ss.s`, `YYYY/MM/DD`, or `hh:mm[:ss.s]` (on the day starting at `day0`).
fn parse_time(s: &str, day0: f64) -> Result<f64> {
    let s = s.trim();
    let parts: Vec<&str> = s.split('/').collect();
    let (day, clock) = match parts.as_slice() {
        [clock] => (day0, Some(*clock)),
        [y, m, d] => (date(y, m, d)?, None),
        [y, m, d, clock] => (date(y, m, d)?, Some(*clock)),
        _ => bail!("bad time '{s}'"),
    };
    Ok(day + clock.map(parse_clock).transpose()?.unwrap_or(0.0))
}

fn date(y: &str, m: &str, d: &str) -> Result<f64> {
    let p = |x: &str| x.trim().parse::<i64>().with_context(|| format!("bad date field '{x}'"));
    Ok(date_to_mjd_sec(p(y)?, p(m)? as u32, p(d)? as u32))
}

/// `hh:mm[:ss.s]` -> seconds.
fn parse_clock(s: &str) -> Result<f64> {
    let f: Vec<f64> = s.split(':').map(|x| x.trim().parse::<f64>()).collect::<Result<_, _>>().with_context(|| format!("bad time '{s}'"))?;
    match f.as_slice() {
        [h, m] => Ok(h * 3600.0 + m * 60.0),
        [h, m, sec] => Ok(h * 3600.0 + m * 60.0 + sec),
        _ => bail!("bad time '{s}'"),
    }
}

/// `hh:mm:ss` or plain seconds.
fn parse_duration(s: &str) -> Result<f64> {
    if s.contains(':') { parse_clock(s) } else { s.trim().parse().with_context(|| format!("bad duration '{s}'")) }
}

#[derive(Debug)]
struct UvRange {
    lo: f64,
    hi: f64,
    wavelengths: bool,
}

fn parse_uvrange(s: &str) -> Result<Vec<UvRange>> {
    let mut out = Vec::new();
    for tok in s.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let split = tok.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(tok.len());
        let (num, unit) = tok.split_at(split);
        let (scale, wavelengths) = match unit.trim() {
            "" | "m" => (1.0, false),
            "km" => (1e3, false),
            "lambda" | "l" => (1.0, true),
            "klambda" | "kl" => (1e3, true),
            "Mlambda" | "ml" | "Ml" => (1e6, true),
            u => bail!("unknown uvrange unit '{u}'"),
        };
        let v = |x: &str| x.trim().parse::<f64>().map(|x| x * scale).with_context(|| format!("bad uvrange value '{x}'"));
        let (lo, hi) = if let Some(x) = num.strip_prefix('<') {
            (f64::NEG_INFINITY, v(x)?)
        } else if let Some(x) = num.strip_prefix('>') {
            (v(x)?, f64::INFINITY)
        } else if let Some((a, b)) = num.split_once('~') {
            (v(a)?, v(b)?)
        } else {
            bail!("uvrange '{tok}' needs a range like 0~1000, <500 or >500");
        };
        out.push(UvRange { lo, hi, wavelengths });
    }
    Ok(out)
}

/// Shell-style glob with `*` and `?`, case-sensitive.
fn glob(pat: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn id_sets() {
        let s = IdSet::parse("1,3~5,>8,!4", &[]).unwrap();
        let got: Vec<i64> = (0..12).filter(|&i| s.contains(i)).collect();
        assert_eq!(got, vec![1, 3, 5, 9, 10, 11]);
        let s = IdSet::parse("!2", &[]).unwrap();
        assert!(s.contains(1) && !s.contains(2));
        let s = IdSet::parse("src*", &names(&["src1", "cal", "src2"])).unwrap();
        assert_eq!(s.ids_below(3), vec![0, 2]);
        assert!(IdSet::parse("nope", &names(&["src1"])).is_err());
    }

    #[test]
    fn globs() {
        assert!(glob("*PHASE*", "CALIBRATE_PHASE#ON_SOURCE"));
        assert!(glob("W?8", "W08"));
        assert!(!glob("W08", "W080"));
    }

    #[test]
    fn channels() {
        assert_eq!(parse_chans("1~3;7", 10).unwrap(), vec![1, 2, 3, 7]);
        assert_eq!(parse_chans("0~8^4", 10).unwrap(), vec![0, 4, 8]);
        assert_eq!(parse_chans(">7", 10).unwrap(), vec![8, 9]);
        assert!(parse_chans("20~30", 10).is_err());
    }

    #[test]
    fn baselines() {
        let n = names(&["A", "B", "C"]);
        let m = PairMatrix::parse("A&B", &n, 3, false).unwrap();
        assert!(m.get(0, 1) && m.get(1, 0) && !m.get(0, 0) && !m.get(0, 2));
        let m = PairMatrix::parse("A&&&", &n, 3, false).unwrap();
        assert!(m.get(0, 0) && !m.get(0, 1));
        let m = PairMatrix::parse("A,B&", &n, 3, false).unwrap();
        assert!(m.get(0, 1) && !m.get(0, 0) && !m.get(1, 2));
        // As in casacore, a bare list is cross-only, so negating it keeps C's auto.
        let m = PairMatrix::parse("!C", &n, 3, false).unwrap();
        assert!(m.get(0, 1) && m.get(0, 0) && m.get(2, 2) && !m.get(0, 2));
        let m = PairMatrix::parse("A", &n, 3, false).unwrap();
        assert!(m.get(0, 1) && m.get(0, 2) && !m.get(0, 0) && !m.get(1, 2));
    }

    #[test]
    fn times_and_uv() {
        let day0 = date_to_mjd_sec(2026, 1, 1);
        assert_eq!(parse_time("01:00:30", day0).unwrap(), day0 + 3630.0);
        assert_eq!(parse_time("2026/01/02/00:00:10", day0).unwrap(), day0 + 86410.0);
        let u = parse_uvrange("1~2klambda").unwrap();
        assert_eq!((u[0].lo, u[0].hi, u[0].wavelengths), (1e3, 2e3, true));
        assert!(parse_uvrange("1~2parsecs").is_err());
    }
}
