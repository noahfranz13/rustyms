"""rustyms: fast plotms-style density plots of CASA Measurement Sets.

Use it from CASA (or any Python with this package installed)::

    import rustyms
    rustyms.plot("my.ms", xaxis="uvwave", yaxis="amp", ydatacolumn="corrected",
                 spw="0:10~50", plotfile="amp_uvwave.png")
    rustyms.plot("my.ms", gui=True)   # interactive window

Parameter names and values follow plotms.
"""

import os
import shutil
import subprocess
import sysconfig
import warnings

from . import _rustyms

__version__ = _rustyms.__version__
__all__ = ["plot"]


def _text(value):
    """A selection or averaging value as rustyms expects it: plotms-style
    strings, also accepting numbers and lists of them (e.g. spw=[0, 2])."""
    if value is None:
        return ""
    if isinstance(value, (list, tuple)):
        return ",".join(_text(v) for v in value)
    return str(value)


def _executable():
    """The rustyms program installed with this package (in the environment's
    scripts folder), or one on PATH."""
    name = "rustyms.exe" if os.name == "nt" else "rustyms"
    for scheme in (None, "posix_user", "nt_user", "osx_framework_user"):
        try:
            folder = sysconfig.get_path("scripts", scheme) if scheme else sysconfig.get_path("scripts")
        except KeyError:
            continue
        path = os.path.join(folder, name)
        if os.access(path, os.X_OK):
            return path
    found = shutil.which(name)
    if found is None:
        raise RuntimeError("can't find the rustyms program that opens the window; it's installed with this package")
    return found


def _open_window(args):
    """Open the interactive window as the rustyms program, so it loads the
    system's graphics libraries rather than any bundled with this Python
    (as conda's and CASA's are), which may not work with the system's
    drivers. Returns the process."""
    argv = [_executable(), args.pop("vis"), "--gui"]
    for key, value in args.items():
        if isinstance(value, bool):
            if value:
                argv.append(f"--{key}")
        else:
            argv += [f"--{key}", str(value)]
    return subprocess.Popen(argv)


def plot(
    vis,
    xaxis="time",
    yaxis="amp",
    xdatacolumn="data",
    ydatacolumn="data",
    coloraxis="none",
    field="",
    spw="",
    timerange="",
    uvrange="",
    antenna="",
    scan="",
    correlation="",
    array="",
    observation="",
    intent="",
    feed="",
    avgtime="",
    avgchannel="",
    avgscan=False,
    avgfield=False,
    avgspw=False,
    scalar=False,
    iteraxis="none",
    gridrows=1,
    gridcols=1,
    xselfscale=False,
    yselfscale=False,
    xsharedaxis=False,
    ysharedaxis=False,
    plotfile=None,
    width=1200,
    height=800,
    gui=False,
):
    """Plot a Measurement Set, like CASA's plotms, binning every selected
    sample into the plot's pixels.

    Axes (xaxis, yaxis, coloraxis): time, uvdist, uvwave, u, v, w, uwave,
        vwave, wwave, freq, chan, scan, field, spw, corr, ant1, ant2,
        baseline, row, interval, observation, intent, feed1, feed2, amp,
        phase, real, imag, wt, wtamp, wtsp, sigma, sigmasp, flag, flagrow
        (and plotms's aliases). coloraxis="none" colors pixels by how many
        samples they hold.
    Data columns (xdatacolumn, ydatacolumn): data, corrected, model,
        corrected-model, data-model, corrected/model, data/model, each
        optionally with _vector or _scalar. A visibility color axis uses
        ydatacolumn.
    Selection (field, spw, timerange, uvrange, antenna, scan, correlation,
        array, observation, intent, feed): CASA MSSelection strings, e.g.
        spw="0:10~50", antenna="ea01&ea02", correlation="RR,LL". Numbers and
        lists of numbers work too (spw=[0, 2], scan=3).
    Averaging: avgtime (seconds), avgchannel (channels), avgscan, avgfield,
        avgspw, scalar.
    Iteration: iteraxis (scan, field, spw, baseline, antenna, time, corr) with
        gridrows x gridcols panels per page, xselfscale/yselfscale (same
        ranges) and xsharedaxis/ysharedaxis.
    Output: plotfile (default "<yaxis>_vs_<xaxis>.png"; several pages get
        _1, _2, ... appended), width and height in pixels.

    With gui=True, opens the interactive window instead (pre-filled with
    these settings) as a separate program, and returns its process (a
    subprocess.Popen) right away, so CASA stays usable.

    Otherwise returns a dict summarizing the plot: nsamples, npanels, files
    (the PNGs written), xrange, yrange, color, warnings and seconds. Warnings
    are also issued as Python warnings. Raises RuntimeError on bad arguments
    or unreadable data.
    """
    if plotfile is None:
        plotfile = f"{yaxis}_vs_{xaxis}.png".replace("/", "_").replace("*", "_")
    args = dict(
        vis=str(vis),
        xaxis=str(xaxis),
        yaxis=str(yaxis),
        xdatacolumn=str(xdatacolumn),
        ydatacolumn=str(ydatacolumn),
        coloraxis=_text(coloraxis) or "none",
        field=_text(field),
        spw=_text(spw),
        timerange=_text(timerange),
        uvrange=_text(uvrange),
        antenna=_text(antenna),
        scan=_text(scan),
        correlation=_text(correlation),
        array=_text(array),
        observation=_text(observation),
        intent=_text(intent),
        feed=_text(feed),
        avgtime=_text(avgtime),
        avgchannel=_text(avgchannel),
        avgscan=bool(avgscan),
        avgfield=bool(avgfield),
        avgspw=bool(avgspw),
        scalar=bool(scalar),
        iteraxis=_text(iteraxis) or "none",
        gridrows=int(gridrows),
        gridcols=int(gridcols),
        xselfscale=bool(xselfscale),
        yselfscale=bool(yselfscale),
        xsharedaxis=bool(xsharedaxis),
        ysharedaxis=bool(ysharedaxis),
        plotfile=str(plotfile),
        width=int(width),
        height=int(height),
    )
    if gui:
        return _open_window(args)
    summary = _rustyms.plot(args)
    for w in summary["warnings"]:
        warnings.warn(w, stacklevel=2)
    return summary
