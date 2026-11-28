"""Check the averaging modes mstransform can't do (avgspw, scalar) and the
weight/flag axes under averaging, against direct numpy calculations.

Usage: python3 verify_avg_numpy.py <rustyms binary> <test.ms> <spw.ms> <scratch dir>
  test.ms from make_test_ms.py, spw.ms from make_spw_ms.py
"""
import os, re, subprocess, sys
import numpy as np
import casatools

BIN, MS, SPWMS, SCRATCH = sys.argv[1:5]
tb = casatools.table()


def rustyms(vis, xaxis, yaxis, ydc, extra):
    png = os.path.join(SCRATCH, "verify_avg_numpy.png")
    out = subprocess.run([BIN, vis, "--xaxis", xaxis, "--yaxis", yaxis, "--ydatacolumn", ydc, "--plotfile", png, *extra],
                         capture_output=True, text=True)
    if out.returncode != 0:
        return f"error: {out.stderr.strip().splitlines()[-1]}"
    n = int(re.search(r"plotted (\d+) samples", out.stdout).group(1))
    rng = [tuple(map(float, m)) for m in re.findall(r"range: \[(\S+), (\S+)\]", out.stdout)]
    return n, rng[0], rng[1]


def by_dd(vis, cols):
    """{ddid: {col: array}} with array columns shaped (corr, chan, row)."""
    tb.open(vis)
    out = {}
    for dd in np.unique(tb.getcol("DATA_DESC_ID")):
        t = tb.query(f"DATA_DESC_ID=={dd}")
        out[int(dd)] = {c: t.getcol(c) for c in cols}
        t.close()
    tb.close()
    return out


def chan_freqs(vis):
    tb.open(vis + "/SPECTRAL_WINDOW")
    f = [tb.getcell("CHAN_FREQ", r) for r in range(tb.nrows())]
    tb.close()
    return f


def summary(xs, ys):
    x, y = np.concatenate(xs), np.concatenate(ys)
    return len(x), (x.min(), x.max()), (y.min(), y.max())


def avgspw_expected():
    """amp vs chan and real vs freq with avgspw on spw.ms (DATA, 1/SIGMA^2 weights)."""
    d = by_dd(SPWMS, ["TIME", "ANTENNA1", "ANTENNA2", "DATA", "FLAG", "SIGMA"])
    freqs = chan_freqs(SPWMS)  # spw == ddid here
    num, den, fsum, n = {}, {}, {}, {}
    for dd, c in d.items():
        w = 1.0 / c["SIGMA"] ** 2  # (corr, row)
        for r in range(len(c["TIME"])):
            key = (c["TIME"][r], c["ANTENNA1"][r], c["ANTENNA2"][r])
            ok = ~c["FLAG"][:, :, r]
            wr = np.where(ok, w[:, r][:, None], 0.0)
            num[key] = num.get(key, 0) + wr * c["DATA"][:, :, r]
            den[key] = den.get(key, 0) + wr
            fsum[key] = fsum.get(key, 0) + np.where(ok, freqs[dd][None, :], 0.0)
            n[key] = n.get(key, 0) + ok
    amps, chans, reals, fs = [], [], [], []
    for key in num:
        m = n[key] > 0
        mean = num[key][m] / den[key][m]
        amps.append(np.abs(mean)); reals.append(mean.real)
        chans.append(np.broadcast_to(np.arange(16)[None, :], m.shape)[m])
        fs.append((fsum[key][m] / n[key][m]) / 1e9)
    return {"amp vs chan": summary(chans, amps), "real vs freq": summary(fs, reals)}


def scalar_chan_expected(nbin=4):
    """Scalar-averaged amp vs chan with avgchannel 4 on test.ms (DATA)."""
    d = by_dd(MS, ["DATA", "FLAG", "FLAG_ROW", "SIGMA"])
    chans, amps = [], []
    for c in d.values():
        ncorr, nchan, nrow = c["DATA"].shape
        nout = nchan // nbin
        ok = ~(c["FLAG"] | c["FLAG_ROW"][None, None, :])
        w = np.where(ok, (1.0 / c["SIGMA"] ** 2)[:, None, :], 0.0)[:, : nout * nbin].reshape(ncorr, nout, nbin, nrow)
        a = np.abs(c["DATA"])[:, : nout * nbin].reshape(ncorr, nout, nbin, nrow)
        okb = ok[:, : nout * nbin].reshape(ncorr, nout, nbin, nrow).any(axis=2)
        mean = (w * a).sum(axis=2) / np.where(okb, w.sum(axis=2), 1)
        amps.append(mean[okb]); chans.append(np.broadcast_to(np.arange(nout)[None, :, None], okb.shape)[okb])
    return summary(chans, amps)


def wtsp_chan_expected(nbin=4):
    """Summed WEIGHT_SPECTRUM vs average channel, avgchannel 4 on test.ms."""
    d = by_dd(MS, ["WEIGHT_SPECTRUM", "FLAG", "FLAG_ROW"])
    chans, wts = [], []
    for c in d.values():
        ncorr, nchan, nrow = c["WEIGHT_SPECTRUM"].shape
        nout = nchan // nbin
        ok = ~(c["FLAG"] | c["FLAG_ROW"][None, None, :])
        w = np.where(ok, c["WEIGHT_SPECTRUM"], 0.0)[:, : nout * nbin].reshape(ncorr, nout, nbin, nrow)
        okb = ok[:, : nout * nbin].reshape(ncorr, nout, nbin, nrow).any(axis=2)
        wts.append(w.sum(axis=2)[okb]); chans.append(np.broadcast_to(np.arange(nout)[None, :, None], okb.shape)[okb])
    return summary(chans, wts)


def flag_chan_expected(nbin=4):
    """flag vs average channel: every bin is plotted; flag = 1 when all its samples are flagged."""
    d = by_dd(MS, ["FLAG", "FLAG_ROW"])
    chans, flags = [], []
    for c in d.values():
        ncorr, nchan, nrow = c["FLAG"].shape
        nout = nchan // nbin
        f = (c["FLAG"] | c["FLAG_ROW"][None, None, :])[:, : nout * nbin].reshape(ncorr, nout, nbin, nrow).all(axis=2)
        flags.append(f.astype(float).ravel()); chans.append(np.broadcast_to(np.arange(nout)[None, :, None], f.shape).ravel())
    return summary(chans, flags)


spw = avgspw_expected()
CASES = [
    ("avgspw amp vs chan", spw["amp vs chan"], (SPWMS, "chan", "amp", "data", ["--avgspw"])),
    ("avgspw real vs freq", spw["real vs freq"], (SPWMS, "freq", "real", "data", ["--avgspw"])),
    ("scalar avgchannel 4", scalar_chan_expected(), (MS, "chan", "amp", "data", ["--avgchannel", "4", "--scalar"])),
    ("wtsp sum, avgchannel 4", wtsp_chan_expected(), (MS, "chan", "wtsp", "corrected", ["--avgchannel", "4"])),
    ("flag, avgchannel 4", flag_chan_expected(), (MS, "chan", "flag", "data", ["--avgchannel", "4"])),
]
fails = 0
for name, want, args in CASES:
    got = rustyms(*args)
    ok = (isinstance(got, tuple) and want[0] == got[0]
          and np.allclose(want[1], got[1], rtol=1e-5, atol=1e-6) and np.allclose(want[2], got[2], rtol=1e-5, atol=1e-6))
    fails += not ok
    print(f"{'PASS' if ok else 'FAIL'}  {name}")
    if not ok:
        print(f"      numpy:   {want}\n      rustyms: {got}")
print(f"\n{len(CASES) - fails}/{len(CASES)} passed")
sys.exit(1 if fails else 0)
