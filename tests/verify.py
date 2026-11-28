"""Check rustyms against casatools on a test MS.

Row selection comes from casacore's own MSSelection (ms.msselect) and
channel selection from ms.msseltoindex. Axis values are recomputed with
numpy from the raw columns. For each case, the number of plotted samples
must match exactly and the x/y data ranges to float32 precision.

Usage: python3 verify.py <path/to/rustyms binary> <test.ms>
"""
import os, re, subprocess, sys, tempfile
import numpy as np
import casatools

BIN, MS = sys.argv[1], sys.argv[2]
C = 299792458.0
tb, mstool = casatools.table(), casatools.ms()

def sub(name, col):
    tb.open(f"{MS}/{name}")
    v = [tb.getcell(col, r) for r in range(tb.nrows())]
    tb.close()
    return v

CHAN_FREQ = sub("SPECTRAL_WINDOW", "CHAN_FREQ")
CORR_TYPE = sub("POLARIZATION", "CORR_TYPE")
DD_SPW = sub("DATA_DESCRIPTION", "SPECTRAL_WINDOW_ID")
DD_POL = sub("DATA_DESCRIPTION", "POLARIZATION_ID")
NANT = len(sub("ANTENNA", "NAME"))
CORR_NAMES = {5: "RR", 6: "RL", 7: "LR", 8: "LL", 9: "XX", 10: "XY", 11: "YX", 12: "YY"}
MSSELECT = dict(field="field", spw="spw", timerange="time", uvrange="uvdist", antenna="baseline",
                scan="scan", array="array", observation="observation", intent="scanintent",
                feed="feed", correlation="polarization")
COLS = {"data": "DATA", "corrected": "CORRECTED_DATA", "model": "MODEL_DATA"}

tb.open(MS)
HAS = set(tb.colnames())
ROW_OF = {k: r for r, k in enumerate(zip(tb.getcol("DATA_DESC_ID"), tb.getcol("TIME"),
                                          tb.getcol("ANTENNA1"), tb.getcol("ANTENNA2")))}


def selected_rows(sel, dd):
    """Main-table rows of data description `dd` selected by casacore MSSelection."""
    mstool.open(MS)
    try:
        items = {MSSELECT[k]: v for k, v in sel.items()}
        items["taql"] = f"DATA_DESC_ID=={dd}"
        if not mstool.msselect(items) or mstool.nrow(True) == 0:
            return np.array([], int)
        d = mstool.getdata(["time", "antenna1", "antenna2"], ifraxis=False)
        return np.sort([ROW_OF[(dd, t, a, b)] for t, a, b in zip(d["time"], d["antenna1"], d["antenna2"])])
    finally:
        mstool.close()


def vis_fn(axis):
    return {"amp": np.abs, "wtamp": np.abs, "phase": lambda c: np.angle(c, deg=True),
            "real": np.real, "imag": np.imag}[axis]


def vis_value(t, axis, dc):
    f = vis_fn(axis)
    get = lambda name: t.getcol(COLS[name] if COLS[name] in HAS or name != "corrected" else "DATA")
    dc = {"residual": "corrected-model"}.get(dc, dc)
    scalar = dc.endswith("_scalar")
    dc = dc.replace("_scalar", "").replace("_vector", "")
    for op in "-/":
        if op in dc:
            a, b = (get(x) for x in dc.split(op))
            comb = (lambda x, y: x - y) if op == "-" else (lambda x, y: x / y)
            with np.errstate(all="ignore"):
                return comb(f(a), f(b)) if scalar else f(comb(a, b))
    return f(get(dc))


def axis_value(t, axis, dc, spw, pol, rows):
    s = lambda col: t.getcol(col)[None, None, :]
    freq = np.asarray(CHAN_FREQ[spw])[None, :, None]
    uvw = t.getcol("UVW")
    uvd = np.hypot(uvw[0], uvw[1])[None, None, :]
    if axis in ("amp", "phase", "real", "imag"):
        return vis_value(t, axis, dc)
    return {
        "scan": lambda: s("SCAN_NUMBER"), "field": lambda: s("FIELD_ID"), "time": lambda: s("TIME"),
        "interval": lambda: s("INTERVAL"), "spw": lambda: np.array(spw)[None, None, None],
        "chan": lambda: np.arange(freq.size)[None, :, None], "freq": lambda: freq / 1e9,
        "corr": lambda: np.asarray(CORR_TYPE[pol])[:, None, None],
        "ant1": lambda: s("ANTENNA1"), "ant2": lambda: s("ANTENNA2"),
        "baseline": lambda: (NANT + 1) * s("ANTENNA1") - s("ANTENNA1") * (s("ANTENNA1") + 1) // 2 + s("ANTENNA2"),
        "row": lambda: rows[None, None, :], "observation": lambda: s("OBSERVATION_ID"),
        "intent": lambda: s("STATE_ID"), "feed1": lambda: s("FEED1"), "feed2": lambda: s("FEED2"),
        "wt": lambda: t.getcol("WEIGHT")[:, None, :],
        "wtamp": lambda: t.getcol("WEIGHT")[:, None, :] * vis_value(t, "amp", dc),
        "wtsp": lambda: t.getcol("WEIGHT_SPECTRUM") if "WEIGHT_SPECTRUM" in HAS else t.getcol("WEIGHT")[:, None, :],
        "sigma": lambda: t.getcol("SIGMA")[:, None, :],
        "sigmasp": lambda: t.getcol("SIGMA_SPECTRUM") if "SIGMA_SPECTRUM" in HAS else t.getcol("SIGMA")[:, None, :],
        "flag": lambda: (t.getcol("FLAG") | t.getcol("FLAG_ROW")[None, None, :]).astype(float),
        "flagrow": lambda: s("FLAG_ROW").astype(float),
        "uvdist": lambda: uvd, "uvwave": lambda: uvd * freq / C,
        "u": lambda: uvw[0][None, None, :], "v": lambda: uvw[1][None, None, :], "w": lambda: uvw[2][None, None, :],
        "uwave": lambda: uvw[0][None, None, :] * freq / C, "vwave": lambda: uvw[1][None, None, :] * freq / C,
        "wwave": lambda: uvw[2][None, None, :] * freq / C,
    }[axis]()


def expected(xaxis, yaxis, xdc="data", ydc="data", **sel):
    chan_ranges = mstool.msseltoindex(MS, spw=sel["spw"])["channel"] if "spw" in sel else None
    corrs = [c.strip().upper() for c in sel.get("correlation", "").split(",") if c.strip()]
    include_flagged = xaxis in ("flag", "flagrow") or yaxis in ("flag", "flagrow")
    xs, ys = [], []
    for dd in range(len(DD_SPW)):
        rows = selected_rows(sel, dd)
        if len(rows) == 0:
            continue
        t = tb.selectrows(rows.tolist())
        try:
            expected_dd(t, dd, rows, xaxis, yaxis, xdc, ydc, chan_ranges, corrs, include_flagged, xs, ys)
        finally:
            t.close()
    if not xs:
        return 0, None, None
    x, y = np.concatenate(xs), np.concatenate(ys)
    return len(x), (x.min(), x.max()), (y.min(), y.max())


def expected_dd(t, dd, rows, xaxis, yaxis, xdc, ydc, chan_ranges, corrs, include_flagged, xs, ys):
    spw, pol = DD_SPW[dd], DD_POL[dd]
    nchan, ncorr = len(CHAN_FREQ[spw]), len(CORR_TYPE[pol])
    cmask = np.ones(nchan, bool)
    if chan_ranges is not None:
        cmask[:] = False
        for w, a, b, st in chan_ranges:
            if w == spw:
                cmask[a:b + 1:st] = True
    pmask = np.array([not corrs or CORR_NAMES[c] in corrs for c in CORR_TYPE[pol]])
    shape = (ncorr, nchan, t.nrows())
    flag = t.getcol("FLAG") | t.getcol("FLAG_ROW")[None, None, :]
    x = np.broadcast_to(axis_value(t, xaxis, xdc, spw, pol, rows), shape)
    y = np.broadcast_to(axis_value(t, yaxis, ydc, spw, pol, rows), shape)
    m = pmask[:, None, None] & cmask[None, :, None] & np.isfinite(x) & np.isfinite(y)
    if not include_flagged:
        m &= ~flag
    xs.append(x[m]); ys.append(y[m])


def rustyms(xaxis, yaxis, xdc="data", ydc="data", **sel):
    png = os.path.join(tempfile.gettempdir(), "rustyms_verify.png")
    args = [BIN, MS, "--xaxis", xaxis, "--yaxis", yaxis, "--xdatacolumn", xdc, "--ydatacolumn", ydc, "--plotfile", png]
    args += [a for k, v in sel.items() for a in (f"--{k}", v)]
    out = subprocess.run(args, capture_output=True, text=True)
    if out.returncode != 0:
        return f"error: {out.stderr.strip().splitlines()[-1]}"
    n = int(re.search(r"plotted (\d+) samples", out.stdout).group(1))
    rng = [tuple(map(float, m)) for m in re.findall(r"range: \[(\S+), (\S+)\]", out.stdout)]
    return n, rng[0], rng[1]


CASES = [
    # axes and data columns
    ("time", "amp", {}), ("uvdist", "amp", {"ydc": "corrected"}),
    ("uvwave", "phase", {"ydc": "corrected-model"}), ("freq", "real", {"ydc": "data/model"}),
    ("chan", "imag", {"ydc": "corrected/model_scalar"}), ("time", "amp", {"ydc": "data-model_scalar"}),
    ("phase", "amp", {"xdc": "model", "ydc": "residual"}), ("corr", "wtsp", {}),
    ("baseline", "sigmasp", {}), ("scan", "wtamp", {"ydc": "corrected"}), ("field", "wt", {}),
    ("spw", "sigma", {}), ("u", "v", {}), ("uwave", "vwave", {}), ("w", "wwave", {}),
    ("interval", "ant1", {}), ("ant2", "row", {}), ("observation", "intent", {}),
    ("feed1", "feed2", {}), ("flag", "flagrow", {}),
    # selections
    ("time", "amp", {"field": "src2"}), ("time", "amp", {"field": "1"}), ("time", "amp", {"field": "src*"}),
    ("chan", "amp", {"spw": "0:20~40;50"}), ("chan", "amp", {"spw": "1"}), ("chan", "amp", {"spw": "*:5~10"}),
    ("chan", "amp", {"spw": "0:0~63^4"}), ("chan", "amp", {"spw": "0,1:3~7"}),
    ("baseline", "amp", {"antenna": "W08&N08"}), ("baseline", "amp", {"antenna": "W08"}),
    ("baseline", "amp", {"antenna": "W08&&&"}), ("baseline", "amp", {"antenna": "W08,N08&"}),
    ("baseline", "amp", {"antenna": "!W16"}), ("baseline", "amp", {"antenna": "W0*&&"}),
    ("baseline", "amp", {"antenna": "0~3&&4"}), ("baseline", "amp", {"antenna": "W08;N08&E08"}),
    ("scan", "amp", {"scan": "2~3"}), ("scan", "amp", {"scan": ">4"}), ("scan", "amp", {"scan": "<3,6"}),
    ("corr", "amp", {"correlation": "RR"}), ("corr", "amp", {"correlation": "RL,LR"}),
    ("intent", "amp", {"intent": "*PHASE*"}), ("intent", "amp", {"intent": "1"}),
    ("time", "amp", {"timerange": "12:31:00~12:33:00"}), ("time", "amp", {"timerange": ">12:40:00"}),
    ("time", "amp", {"timerange": "12:31:05"}), ("time", "amp", {"timerange": "2025/12/31/12:35:00+0:02:00"}),
    ("uvdist", "amp", {"uvrange": "<5km"}), ("uvdist", "amp", {"uvrange": "1000~3000"}),
    ("uvwave", "amp", {"uvrange": "20~60klambda"}), ("uvwave", "amp", {"uvrange": ">300klambda"}),
    ("time", "amp", {"observation": "0"}), ("time", "amp", {"array": "0"}), ("time", "amp", {"feed": "0"}),
    ("uvdist", "amp", {"field": "src1", "spw": "0:10~20", "antenna": "N0*", "correlation": "LL",
                       "uvrange": ">10km", "ydc": "corrected"}),
]

fails = 0
for xaxis, yaxis, kw in CASES:
    kw = dict(kw)
    dcs = {"xdc": kw.pop("xdc", "data"), "ydc": kw.pop("ydc", "data")}
    label = f"{yaxis} vs {xaxis} {dcs['ydc'] if dcs['ydc'] != 'data' else ''} {kw or ''}".strip()
    try:
        want = expected(xaxis, yaxis, **dcs, **kw)
    except Exception as e:
        want = f"casa error: {str(e).splitlines()[0][:100]}"
    got = rustyms(xaxis, yaxis, **dcs, **kw)
    ok = (isinstance(want, tuple) and isinstance(got, tuple) and want[0] == got[0]
          and np.allclose(want[1], got[1], rtol=1e-5, atol=1e-6)
          and np.allclose(want[2], got[2], rtol=1e-5, atol=1e-6))
    fails += not ok
    print(f"{'PASS' if ok else 'FAIL'}  {label}")
    if not ok:
        print(f"      casa:    {want}\n      rustyms: {got}")
print(f"\n{len(CASES) - fails}/{len(CASES)} passed")
sys.exit(1 if fails else 0)
