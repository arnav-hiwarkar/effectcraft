"""Scene plans and reduction shared by the export census and its offline reader."""
import statistics
from fractions import Fraction

FRAMES = dict(demo=300, title=180, cards=90, moving=60, grid=60, footage=60,
              fractal=30, three=30, mattes=30, mblur=30, moving4k=30, cards4k=30,
              alpha=60, deep=30, odd=60)


def expected_plan(scene):
    comp = "EffectCraft Intro" if scene == "demo" else "Main"
    w, h = ((3840, 2160) if scene.endswith("4k") else
            (1919, 1079) if scene == "odd" else (1920, 1080))
    n = FRAMES[scene]
    fps = Fraction(30000, 1001) if scene == "demo" else Fraction(30)
    fmt = {"alpha": "png", "deep": "hevc"}.get(scene, "h264")
    audio = scene == "footage"
    opts = ["--audio", "on" if audio else "off", "--keyint", str(min(30, n // 3))]
    if fmt == "png":
        opts = ["--channels", "rgba"]
    if fmt == "hevc":
        opts += ["--profile", "main10", "--rate-control", "quality", "--video-quality", "70"]
    return dict(scene=scene, comp=comp, frames=n, fps=str(fps), fmt=fmt, opts=opts,
                width=w & ~1, height=h & ~1, requested=[w, h], audio=audio)


def comparison(rows, base="base", head="plain", *, paired=False):
    result = {}
    for metric in ("ns", "kib"):
        before, after = (statistics.median(r[s][metric] for r in rows) for s in (base, head))
        ratio = (statistics.median(r[base][metric] / r[head][metric] for r in rows)
                 if paired else before / after)
        result[metric] = dict(base=before, head=after, ratio=ratio)
    return result


def aggregate(scenes, metric):
    if scenes.keys() != FRAMES.keys():
        raise ValueError("incomplete scene matrix")
    ratios = {k: v[metric]["ratio"] for k, v in scenes.items()}
    worst = min(ratios, key=ratios.get)
    return dict(geomean=statistics.geometric_mean(ratios.values()), worst=worst,
                worst_ratio=ratios[worst],
                worst_regression_pct=max(0, 100 * (1 / ratios[worst] - 1)))
