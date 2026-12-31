"""Whole-process hardware vs software or Windows native encode, one 30 fps 8-bit BT.709 composition."""
import argparse
from contextlib import contextmanager
import json
import math
from pathlib import Path
import re
import shutil
from statistics import median
import subprocess
import sys
import tempfile
import time

from run import digest


# A repeated field can hide a contradictory route at any nesting level.
def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate calibration receipt field")
    return fields


@contextmanager
def timed_movie(movie, expected):
    """Bind probe and quality results to the MP4 retained from the timed run."""
    if digest(movie) != expected:
        raise ValueError(f"{movie.stem} movie changed before scoring")
    yield
    if digest(movie) != expected:
        raise ValueError(f"{movie.stem} movie changed during scoring")


def score(movie, args, root, retained):
    import numpy as np
    from main10_rd import payload, vmaf_scores

    w, h = args.size
    n = args.frames
    fields = "profile,width,height,codec_name,pix_fmt,color_space,color_transfer,color_primaries,color_range"
    info = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v", "-of", "json",
        "-show_entries", f"stream={fields},time_base,avg_frame_rate:packet=pts,duration,size,flags",
        movie], timeout=180))
    size = payload(info, n)
    stream, = info["streams"]
    expected = dict(width=w, height=h, codec_name=args.codec, pix_fmt="yuv420p", color_range="tv",
                    color_space="bt709", color_transfer="bt709", color_primaries="bt709")
    if any(stream.get(k) != v for k, v in expected.items()):
        raise ValueError(stream)
    raw = retained or root / "decoded.yuv"
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", "-threads", "1", "-i", movie,
                    "-map", "0:v:0", "-fps_mode", "passthrough", "-threads", "1", "-pix_fmt",
                    "yuv420p", "-f", "rawvideo", raw], check=True, timeout=600)
    if raw.stat().st_size != n * w * h * 3 // 2:
        raise ValueError("incomplete decode or extra pictures")
    # Accumulate in frame-sized chunks even for UHD.
    pixels = w * h
    errors = np.zeros(3)
    bias = np.zeros(3)
    luma_sse = []
    with raw.open("rb") as decoded, args.reference.open("rb") as source:
        for _ in range(n):
            for i, length in enumerate((pixels, pixels // 4, pixels // 4)):
                diff = (np.frombuffer(decoded.read(length), np.uint8).astype(np.int32)
                        - np.frombuffer(source.read(length), np.uint8))
                bias[i] += diff.sum(dtype=np.int64)
                sse = int(np.sum(diff * diff, dtype=np.int64))
                errors[i] += sse
                if i == 0:
                    luma_sse.append(sse)
    if min(errors) <= 0:
        raise ValueError("lossless plane cannot supply finite BD-rate")
    psnr = 10 * np.log10(255 ** 2 * n * pixels * np.array([1, .25, .25]) / errors)
    opts = ["-f", "rawvideo", "-pixel_format", "yuv420p", "-video_size", f"{w}x{h}", "-framerate", "30"]
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-xerror", *opts, "-i", raw,
                    *opts, "-i", args.reference.resolve(), "-lavfi",
                    "libvmaf=model=version=vmaf_v0.6.1:log_fmt=json:log_path=scores.json:n_threads=1",
                    "-f", "null", "-"], cwd=root, check=True, timeout=900)
    log = root / "scores.json"
    records = json.loads(log.read_text())["frames"]
    quality = [*psnr.tolist(), *vmaf_scores(records, n)]
    decoded_hash = digest(raw)
    if not retained:
        raw.unlink()
    log.unlink()
    return dict(video_bytes=size, quality=quality, decoded_sha256=decoded_hash, stream=stream,
                mean_error_codes=(bias / (n * pixels * np.array([1, .25, .25]))).tolist(),
                luma_sse=luma_sse, vmaf_frames=[r["metrics"]["vmaf"] for r in records])


def point(rows):
    if len(rows) != 10:
        raise ValueError("need five complete ABBA blocks")
    for key in ("movie_sha256", "encoder", "choice", "probe", "renderer_identity", "frames"):
        if any(row[key] != rows[0][key] for row in rows):
            raise ValueError(f"unstable {key} within one arm and target")
    return round(median(row["wall_us"] for row in rows))


def screen(base, base_us, head, head_us):
    # Same-frame deltas expose transient errors. An unmatched lossless frame
    # has no finite dB delta, so leave this target inconclusive.
    deltas = []
    for a, b in zip(base["luma_sse"], head["luma_sse"], strict=True):
        if a == b:
            deltas.append(0.0)
        elif min(a, b) <= 0:
            return dict(candidate=False, reason="unmatched lossless frame")
        else:
            deltas.append(10 * math.log10(a / b))
    count = math.ceil(len(deltas) / 100)
    mean = sum(deltas) / len(deltas)
    tail = sum(sorted(deltas)[:count]) / count
    ratio = head["video_bytes"] / base["video_bytes"]
    speed = base_us / head_us
    return dict(mean_delta_y_db=mean, worst_1pct_delta_y_db=tail, payload_ratio=ratio, speed=speed,
                candidate=mean >= -.1 and tail >= -.5 and ratio <= 1.35 and speed >= 8.9)


def curves(text):
    result = {}
    fields = ("low", "high", "bd_pct", "peak_pct", "mean_speed", "worst_speed")
    for name, line in zip(("Y", "U", "V", "VMAF", "VMAF-worst-5pct"), text.splitlines(), strict=True):
        metric, *values = line.split()
        row = dict(zip(fields, map(float, values), strict=True))
        if metric != name or not all(map(math.isfinite, row.values())) or row["low"] >= row["high"]:
            raise ValueError("invalid curve")
        result[name] = row
    holds = [name for name, row in result.items()
             if row["bd_pct"] > 2 or row["mean_speed"] < 1.5 or row["worst_speed"] < 1 / 1.05]
    return dict(curves=result, hold=holds, tenfold_across_curves=not holds and
                all(row["worst_speed"] >= 10 for row in result.values()))


ORDER = ("base", "head", "head", "base") * 5
CLOCK = "fresh-process-wall-us"


def validate(args):
    w, h = args.size
    if (any(type(v) is not int or v <= 0 for v in (w, h, args.frames, *args.kbps))
            or w % 2 or h % 2 or len(args.kbps) < 4 or args.codec not in ("h264", "hevc")
            or args.kbps != sorted(set(args.kbps)) or args.reference.stat().st_size != w*h*args.frames*3//2):
        raise ValueError("need even I420 geometry, complete reference and four or more increasing rates")
    # Match render_queue's bitrate clamp before distinct ladder points collapse.
    if args.kbps[0] < 50 or args.kbps[-1] > 500_000:
        raise ValueError("export would clamp a target outside 50..500000 kbps")


def child_cpu():
    # One synchronous export at a time. Include descendants reaped by the
    # exporter. Scoring, source hashing and the Python parent are outside.
    try:
        import resource
    except ImportError:
        return None
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return round((usage.ru_utime + usage.ru_stime) * 1e6)


def encoder_ceiling(row):
    """Conditional process speed with free encoding, unchanged other stages."""
    stages = row.get("stages_s")
    if not stages or stages.get("encode_write") is not None:
        return None
    elapsed = row["wall_us"] / 1e6
    job, render, encode, write = (stages.get(key) for key in ("job", "render", "encode", "write"))
    audio = stages.get("audio")
    if audio is None:
        audio = 0
    if any(type(v) not in (int, float) or not math.isfinite(v) or v < 0
           for v in (elapsed, job, render, encode, write, audio)):
        return None
    if not 0 < max(render, encode, write, audio) <= job <= elapsed:
        return None
    # Savings cannot exceed encoder busy time. Overlapping retained stages
    # must still fit within the job. Never sum concurrent stage durations.
    saved = min(encode, job - max(render, write, audio))
    return elapsed / (elapsed - saved) if saved < elapsed else None


def resources(rows):
    def observed(values):
        return median(values) if all(v is not None for v in values) else None

    cpu = [r.get("child_cpu_us") for r in rows]
    counted = all(type(v) is int and v > 0 for v in cpu)
    return dict(
        child_cpu_ms_per_frame=median(v / r["frames"] / 1000 for v, r in zip(cpu, rows)) if counted else None,
        average_cores=median(v / r["wall_us"] for v, r in zip(cpu, rows)) if counted else None,
        pictures_per_output=observed([r.get("pictures_per_output") for r in rows]),
        packets_per_output=observed([r.get("packets_per_output") for r in rows]),
        model_free_encoder_speed=observed([encoder_ceiling(r) for r in rows]))


def verify_pair(row, arm, index, args, renderer, target, native):
    if native is not None and (native not in ("nvenc", "amf", "qsv") or args.adapter != "d3d12va-probe"):
        raise ValueError("unexpected native comparison")
    if (row["frames"] != args.frames or row["renderer_identity"] != renderer or not renderer
            or row["index"] != index or type(row["wall_us"]) is not int or row["wall_us"] <= 0):
        raise ValueError("invalid frame count, renderer, launch order or wall time")
    if renderer == "none was needed":
        raise ValueError("unexpected passthrough")

    if reported_codec(row, target) != args.codec:
        raise ValueError("encoder settings differ from capture codec")
    if arm == "base" and native is None:
        verify_software(row)
        return
    adapter = f"{native}-probe" if arm == "base" else args.adapter
    size, _ = verify_encoder(row, adapter, target, native_rate=args.native_rate if native else None)
    if size != tuple(args.size):
        raise ValueError("encoder dimensions differ from capture settings")


_AUTO_SELECTION = "automatic selection with installed BD-rate calibration"


# hardware_export scores 8-bit bitrate runs. Require describe_encoder's
# settings immediately before the route, independently of bridge requests.
_SETTINGS = re.compile(
    r"(?:(H\.264)|HEVC(?: \(H\.265\))?, profile Main), ([0-9]+) kbps, "
    r"(?=built-in software encoder \(|hardware encoder: |external encoder \()"
)


def reported_codec(row, target):
    label = row.get("encoder")
    settings = isinstance(label, str) and _SETTINGS.match(label)
    if not settings or settings[2] != str(target):
        raise ValueError("missing or wrong encoder settings for target bitrate")
    return "h264" if settings[1] else "hevc"


# hardware_export rejects reused frames and emits the entire software label.
# Keep these counters in export::pipeline order. Unknown suffixes need review.
_PIPELINE_COUNTERS = re.compile(
    r"(?:, [0-9]+ exact CPU preview lookup hits)?"
    r"(?:, [0-9]+ cached inputs re-encoded)?"
    r"(?:, [0-9]+ direct CPU row packs)?"
    r"(?:, [0-9]+ direct CPU Main10 packs)?"
    r"(?:, [0-9]+ matte encodes reused)?"
    r"(?:, repeated groups planned [0-9]+ frames, loaded [0-9]+)?"
    r"(?:, in-movie replay planned [0-9]+ frames, muxed [0-9]+)?"
)


def software_detail(label):
    """Extract only the route inside the software label, excluding settings and counters."""
    if not isinstance(label, str):
        return None
    settings = _SETTINGS.match(label)
    if not settings:
        return None
    before, _, rest = label[settings.end():].partition("built-in software encoder (")
    detail, close, counters = rest.rpartition(")")
    if not before and close and _PIPELINE_COUNTERS.fullmatch(counters):
        return detail
    return None


def verify_software(row):
    if (row["choice"] != "BuiltInDefault" or row["probe"] is not None or row.get("calibration_key") is not None
            or row.get("encoder_report") != row.get("encoder")
            or software_detail(row.get("encoder")) != "not a hardware encoder"):
        raise ValueError("expected forced software without a probe")


# Mirror hardware_export/pair.rs::encoder_identity, allowing only the
# numeric queue counters and the ordered host summaries from client.rs.
_WAITS = r", host slot waits [0-9]+ \([0-9]+ ns\)"
_AMF_QSV = re.compile(
    r"(, AMF/QSV helper reported ([0-9]+) inputs), ([0-9]+) reads ahead"
    r"(?:, ([0-9]+) writes ready, ([0-9]+) dependent waits, ([0-9]+) spare refusals)?"
    r", write waits [0-9]+ ns" + _WAITS
)
_VT = re.compile(
    r", VT helper reported ((auto|fixed) depth ([1-8])/([1-8])(?: \(trial\))?)"
    r", peak pending [0-9]+, submit [0-9]+ ns"
    r"(?:, forced [0-9]+ \([0-9]+ ns\), pool prefix [0-9]+ full [0-9]+ \([0-9]+ ns\)"
    r", tail [0-9]+ \([0-9]+ ns\))?"
    r"(?:, [0-9]+ windows, last depth [0-9]+ at [0-9]+\.[0-9]{3} fps"
    r"(?:, baseline [0-9]+\.[0-9]{3} fps)?)?" + _WAITS +
    r"(?:, VT helper reported [0-9]+ fresh inputs \([0-9]+ planar\), [0-9]+ repeats"
    r", [0-9]+ B read from slots, [0-9]+ B copied to scratch, [0-9]+ B repacked, fill [0-9]+ ns)?"
    r"(?:, host input [0-9]+ B written, [0-9]+ B reused in slots \([0-9]+ ns\), [0-9]+ proven VT repeats)?"
    r"(?:, host (?:nv12|p010le) surface preparation ([0-9]+)/([0-9]+) inputs, [0-9]+ B written"
    r", [0-9]+ ns of [0-9]+ ns first input to flush \([0-9]+\.[0-9]{3}%, (?:below|at least) 8%, sender only\))?"
)


def encoder_identity(report, adapter, frames):
    if ", host slot waits " not in report and ", AMF/QSV helper reported " not in report:
        return report
    patterns = {"amf-probe": _AMF_QSV, "qsv-probe": _AMF_QSV, "vt-probe": _VT}
    pattern = patterns.get(adapter)
    counters = pattern.search(report) if pattern else None
    if not counters or not _PIPELINE_COUNTERS.fullmatch(report[counters.end():]):
        raise ValueError("unexpected hardware counter report")
    identity = counters[1]
    if adapter == "vt-probe":
        policy, mode, depth, cap, surfaces, inputs = counters.groups()
        if inputs is not None and (int(inputs) != frames or not 1 <= int(surfaces) <= frames):
            raise ValueError("inconsistent VT surface input count")
        if int(depth) > int(cap) or (mode == "fixed" and depth != cap):
            raise ValueError("invalid VT depth")
        identity = ", VT helper reported " + (f"auto depth cap {cap}" if mode == "auto" else policy)
    else:
        # Frame zero has no preceding write. Compact receipts omit the
        # other outcomes, so only extended receipts can prove equality.
        _, inputs, ahead, ready, dependent, refused = counters.groups()
        transitions = max(0, frames - 1)
        if int(inputs) != frames or int(ahead) > transitions:
            raise ValueError("inconsistent AMF/QSV input or read count")
        if ready is not None and sum(map(int, (ahead, ready, dependent, refused))) != transitions:
            raise ValueError("inconsistent AMF/QSV transition counts")
    return report[:counters.start()] + identity


def _unique_settings(pairs):
    settings = dict(pairs)
    if len(settings) != len(pairs):
        raise ValueError("duplicate VT setting")
    return settings


_VT_PREFIX = ", hardware encoder: VideoToolbox (VT rate v1 plan requested, prepared "
_BRIDGE = ", external encoder (hardware execution unverified): "


def picture_settings(row, adapter, target):
    """Compare stable settings only. The scored corpus always runs at 30 fps."""
    codec = reported_codec(row, target)
    profile = "high" if codec == "h264" else "main"
    label = row["encoder"]
    if adapter == "vt-probe":
        payload = label.partition(_VT_PREFIX)[2].partition(")")[0]
        plan = json.loads(payload, object_pairs_hook=_unique_settings)
        # The live bitrate probe serializes only these Point fields. Optional
        # peak, quality and size controls belong to other VT modes.
        integers = {"bit_depth", "bitrate_kbps", "width", "height", "keyint"}
        if (not isinstance(plan, dict) or plan.keys() != integers | {"codec", "profile", "rate"}
                or plan["codec"] != codec or plan["profile"] != profile
                or any(type(plan[k]) is not int for k in integers)
                or not 1 <= plan["keyint"] <= 2**31 - 1
                or plan["bit_depth"] != 8 or plan["bitrate_kbps"] != target
                or plan["rate"] != [30, 1] or any(type(v) is not int for v in plan["rate"])):
            raise ValueError("VT plan differs from scored encoder settings")
        return (plan["width"], plan["height"]), plan["keyint"]

    live = label.partition(_BRIDGE)[2].partition("), ")[2]
    picture, _, request = live.partition(", ")
    match = re.fullmatch(rf"{profile} 8-bit ([1-9][0-9]*)x([1-9][0-9]*) at 30/1", picture.casefold())
    if not match:
        raise ValueError("live picture settings or timing differ from scored encoder")
    mode = request.partition(" ")[0]
    if mode not in ("VBR", "CBR") or not request.startswith(f"{mode} request {target} kbps,"):
        raise ValueError("wrong rate in hardware comparison")
    return (int(match[1]), int(match[2])), mode


def verify_encoder(row, adapter, target, *, native_rate=None, automatic=False):
    """Check route evidence even when every run agrees on identical movie bytes."""
    probe = row["probe"]
    label, report = row.get("encoder"), row.get("encoder_report")
    if not isinstance(label, str) or not isinstance(report, str):
        raise ValueError("missing encoder report")
    if label != encoder_identity(report, adapter, row["frames"]) or "hardware encoding was not used" in report:
        raise ValueError("conflicting encoder report")
    providers = report.count(", hardware encoder: ") + report.count(", external encoder (")
    if (not isinstance(probe, dict) or "checked_packets" not in probe
            or "built-in software encoder" in report or providers != 1
            or report.count(_AUTO_SELECTION) != int(automatic)
            or (automatic and _AUTO_SELECTION not in report.split(", "))):
        raise ValueError("missing or conflicting encoder evidence")

    # Normalization may remove counters, never the installed selection.
    identity = label.partition(", VT helper reported ")[0]
    if automatic and _AUTO_SELECTION not in identity.split(", "):
        raise ValueError("missing installed calibration in encoder identity")

    packets = probe["checked_packets"]
    if adapter == "vt-probe":
        # VT reports prepared settings, never a forced-IDR packet count.
        # encoder_identity can normalize adaptive queue depth in the suffix.
        _, close, audit = identity.partition(_VT_PREFIX)[2].partition(")")
        if (row["choice"] != "PreparedSettingsAccepted" or packets is not None
                or not close
                or (automatic and ("VT rate and timing read back at open" not in audit.split(", ")
                                   or ", no VT property audit" in identity))):
            raise ValueError("expected prepared VideoToolbox settings")
        return picture_settings(row, adapter, target)

    if adapter not in ("nvenc-probe", "amf-probe", "qsv-probe", "vaapi-probe", "mf-probe", "d3d12va-probe"):
        raise ValueError("unknown forced probe adapter")
    api = adapter.removesuffix("-probe").upper()
    # Native comparisons disable B pictures and NVENC trials. Ordinary
    # live probes may check a reordered picture or a longer NVENC trial.
    counts = (3, 4, 7) if api == "NVENC" else (3, 4)
    if native_rate:
        counts = (3,)
    if row["choice"] != "LiveProbeAccepted" or type(packets) is not int or packets not in counts:
        raise ValueError("missing live forced-IDR evidence in hardware comparison")

    # hardware_export may trim trailing AMF/QSV wait counters for identity.
    # The host numbers devices from one. Match its whole clause, so a second
    # count, device or provider cannot hide before the closing parenthesis.
    if (report.count(" (helper reported forced IDR,") != 1
            or report.count("checked packets") != 1 or report.count("device #") != 1
            or not re.match(rf"{api} \(helper reported forced IDR, {packets} checked packets, device #[1-9][0-9]*\), ",
                            label.partition(_BRIDGE)[2])):
        raise ValueError("wrong provider, packet count or device in hardware comparison")

    size, mode = picture_settings(row, adapter, target)
    # Held sessions may repeat the request with a generic bitrate label.
    requests = [field.strip() for field in report.partition(_BRIDGE)[2].split(",") if " request " in field]
    if ((native_rate and mode != native_rate.upper())
            or not requests or requests[0] != f"{mode} request {target} kbps"
            or any(field not in (requests[0], f"bitrate request {target} kbps") for field in requests[1:])):
        raise ValueError("wrong rate in hardware comparison")
    return size, mode


def block_speedups(base, head, field="wall_us"):
    # read_capture has checked five complete ABBA blocks. Compare the two
    # exports per arm within each block before taking the median across blocks.
    if len(base) != len(head) or len(base) != len(ORDER) // 2:
        raise ValueError("incomplete paired comparison")
    def elapsed(rows, i):
        return rows[i][field] + rows[i + 1][field]
    return [elapsed(base, i) / elapsed(head, i) for i in range(0, len(base), 2)]


def paired_speed(base, head, field="wall_us"):
    return median(block_speedups(base, head, field))


def native_summary(report, speeds, paired):
    metrics = curves(report)["curves"]
    failures = [name for name, row in metrics.items()
                if row["bd_pct"] > 0 or row["worst_speed"] < 1]
    if min(speeds) < 1:
        failures.append("same-target wall time")
    if min(paired) < 1:
        failures.append("paired wall time")
    return dict(curves=metrics, hold=failures, regime="cold/HW", minimum_target_speed=min(speeds),
                minimum_paired_speed=min(paired),
                device_and_rate_readback="unverified", automatic=False)


def capture(args, directory, *, env=None, calibration=None, observe=None):
    validate(args)
    helper = Path(args.probe.partition("=")[2])
    if not helper.is_absolute():
        raise ValueError("expected API-probe=ABSOLUTE_PATH")

    def inputs():
        paths = dict(software=args.software, hardware=args.hardware, project=args.project,
                     reference=args.reference, helper=helper)
        if native:
            paths["ffmpeg"] = helper.with_name("ffmpeg.exe")
        return {k: digest(path) for k, path in paths.items()}

    native = getattr(args, "native", None)
    args.adapter = args.probe.partition("=")[0]
    if native is not None and (args.adapter != "d3d12va-probe" or args.software.resolve() != args.hardware.resolve()
                               or native not in ("nvenc", "amf", "qsv") or calibration is not None):
        raise ValueError("use the same hardware_export binary twice and a D3D12VA probe")
    if getattr(args, "native_rate", None) and not native:
        raise ValueError("native rate requires a native comparison")
    if native:
        import os
        args.native_rate = getattr(args, "native_rate", None) or "vbr"
        if args.native_rate not in ("vbr", "cbr"):
            raise ValueError("unsupported native comparison mode")
        env = dict(os.environ if env is None else env, EFFECTCRAFT_HW_FFMPEG=str(helper.with_name("ffmpeg.exe")),
                   EFFECTCRAFT_HW_RATE=args.native_rate, EFFECTCRAFT_HW_BFRAMES="0")
        env.pop("EFFECTCRAFT_NVENC_TRIAL", None)
    hashes = inputs()
    renderer = None
    with (directory / "capture.jsonl").open("x") as output:
        def emit(**data):
            print(json.dumps(data, allow_nan=False), file=output, flush=True)

        emit(sha256=hashes, comp=args.comp, codec=args.codec, size=args.size, frames=args.frames,
             kbps=args.kbps, clock=CLOCK, schema=2 if native else 1, adapter=args.adapter, **({"native": native, "native_rate": args.native_rate} if native else {}),
             calibration=calibration)
        for target in args.kbps:
            runs = {"base": [], "head": []}
            for index, arm in enumerate(ORDER):
                movie = directory / f"{target}-{index}.mp4"
                cmd = ([args.software.resolve(), "--control", "-"] if arm == "base"
                       else [args.hardware.resolve(), "--probe", args.probe])
                if native and arm == "base":
                    cmd = [args.hardware.resolve(), "--probe", f"{native}-probe={helper}"]
                cmd += [args.project.resolve(), args.comp, movie, args.codec, str(target)]
                before = child_cpu()
                start = time.monotonic_ns()
                receipt = subprocess.check_output(cmd, timeout=3600, env=env)
                wall = (time.monotonic_ns() - start) // 1000
                after = child_cpu()
                row = json.loads(receipt, object_pairs_hook=unique_fields)
                row["child_cpu_us"] = after - before if before is not None and after is not None and after > before else None
                renderer = renderer or row["renderer_identity"]
                row.update(wall_us=wall, movie_sha256=digest(movie), index=index)
                verify_pair(row, arm, index, args, renderer, target, native)
                emit(arm=arm, target=target, run=row)
                if observe is not None:
                    observe(target, arm, row)
                runs[arm].append(row)
                if index > 1:
                    movie.unlink()
            for rows in runs.values():
                point(rows)
            if hashes != inputs():
                raise ValueError("inputs changed during sweep")
        emit(captured=True)


def read_capture(directory, reference):
    manifest = directory / "capture.jsonl"
    records = [json.loads(line, object_pairs_hook=unique_fields) for line in manifest.read_bytes().splitlines()]
    if len(records) < 2 or records[-1] != {"captured": True}:
        raise ValueError("incomplete capture")
    header = records[0]
    args = argparse.Namespace(reference=reference, **header)
    validate(args)
    native = header.get("native")
    if native is not None and header.get("native_rate") not in ("vbr", "cbr"):
        raise ValueError("missing or unsupported comparison mode")
    if native is not None and (args.sha256["hardware"] != args.sha256["software"] or not args.sha256.get("ffmpeg") or args.calibration is not None):
        raise ValueError("different builds or unexpected calibration")
    if args.schema != (2 if native is not None else 1) or args.clock != CLOCK or digest(reference) != args.sha256["reference"]:
        raise ValueError("capture schema, clock or reference mismatch")
    if len(records) != 2 + len(args.kbps) * len(ORDER):
        raise ValueError("missing or extra runs")
    renderer = records[1]["run"]["renderer_identity"]
    samples = []
    for block, target in enumerate(args.kbps):
        runs = {"base": [], "head": []}
        for index, arm in enumerate(ORDER):
            record = records[1 + block * len(ORDER) + index]
            if record["arm"] != arm or record["target"] != target:
                raise ValueError("out-of-order capture")
            row = record["run"]
            verify_pair(row, arm, index, args, renderer, target, native)
            runs[arm].append(row)
        for arm, rows in runs.items():
            wall = point(rows)
            movie = directory / f"{target}-{rows[0]['index']}.mp4"
            if digest(movie) != rows[0]["movie_sha256"]:
                raise ValueError("movie changed before scoring")
            samples.append((arm, target, movie, wall))
    return args, records, samples


def evaluate(directory, reference, reducer, receipt, planes=None, expected=None):
    manifest = directory / "capture.jsonl"

    def identities():
        return digest(manifest), digest(reference), digest(reducer)

    before = identities()
    if expected is not None and before[0] != expected:
        raise ValueError("capture digest differs from encoder host")
    args, records, samples = read_capture(directory, reference)
    if planes:
        planes.mkdir()
        shutil.copyfile(reference, planes / "original.i420")
        if digest(planes / "original.i420") != before[1]:
            raise ValueError("reference changed during copy")
    points = []
    screens = {}
    with receipt.open("x") as output, tempfile.TemporaryDirectory(dir=receipt.resolve().parent) as td:
        def emit(**data):
            print(json.dumps(data, allow_nan=False), file=output, flush=True)

        header = records[0]
        header["sha256"]["reducer"] = before[2]
        emit(**header, capture_sha256=before[0], model="vmaf_v0.6.1")
        for record in records[1:-1]:
            emit(**record)
        groups = {}
        for record in records[1:-1]:
            groups.setdefault((record["arm"], record["target"]), []).append(record["run"])
        for arm, target, movie, wall in samples:
            retained = planes / f"{target}-{arm}.i420" if planes else None
            with timed_movie(movie, groups[arm, target][0]["movie_sha256"]):
                result = score(movie, args, Path(td), retained)
            if arm == "base":
                control = result, wall
            else:
                screens[target] = screen(*control, result, wall)
            emit(arm=arm, target=target, median_wall_us=wall,
                 resources=resources(groups[arm, target]), **result)
            points.append(" ".join(map(str, [arm, target, result["video_bytes"], wall, *result["quality"]])))
        # A clipped or nonmonotone BD curve must not erase the per-target evidence.
        if args.schema == 2:
            for target, row in screens.items():
                row.pop("candidate", None)
                row["paired_speed"] = paired_speed(groups["base", target], groups["head", target])
        emit(same_target=screens)
        report = subprocess.check_output([reducer.resolve(), "--wall-us"], text=True,
                                         input="\n".join(points) + "\n", timeout=30)
        if args.schema == 2:
            walls = {(arm, target): wall for arm, target, _, wall in samples}
            summary = native_summary(report, [walls["base", t] / walls["head", t] for t in args.kbps],
                                     [screens[t]["paired_speed"] for t in args.kbps])
            if any("reason" in row for row in screens.values()):
                summary["hold"].append("inconclusive frame comparison")
        else:
            summary = curves(report)
        if before != identities():
            raise ValueError("manifest, reference or reducer changed during scoring")
        read_capture(directory, reference)  # Recheck every retained movie before completion.
        emit(complete=True, **summary)
        print(json.dumps(summary))
        if summary["hold"]:
            raise SystemExit(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = sys.argv[1] if sys.argv[1:2] in (["capture"], ["score"]) else "both"
    if mode != "both":
        parser.add_argument("mode", choices=[mode])
    if mode == "score":
        for name in ("directory", "reference", "reducer", "receipt"):
            parser.add_argument(name, type=Path)
        parser.add_argument("--capture-sha256", required=True)
        parser.add_argument("--planes", type=Path, required=True)
        args = parser.parse_args()
        evaluate(args.directory.resolve(), args.reference, args.reducer, args.receipt,
                 args.planes.resolve(), args.capture_sha256)
        return
    for name in ("software", "hardware"):
        parser.add_argument(name, type=Path)
    if mode == "both":
        parser.add_argument("reducer", type=Path)
    for name in ("project", "reference", "directory" if mode == "capture" else "receipt"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--native", choices=["nvenc", "amf", "qsv"], help="Windows native control for a D3D12VA comparison")
    parser.add_argument("--native-rate", choices=["vbr", "cbr"], help="paired bitrate mode (default vbr)")
    parser.add_argument("--probe", required=True)
    parser.add_argument("--comp", required=True)
    parser.add_argument("--codec", choices=["h264", "hevc"], required=True)
    parser.add_argument("--size", nargs=2, type=int, required=True)
    parser.add_argument("--frames", type=int, required=True)
    parser.add_argument("--kbps", nargs="+", type=int, required=True)
    args = parser.parse_args()
    if mode == "capture":
        args.directory.mkdir()
        capture(args, args.directory.resolve())
        print("Capture only. Quality and speed remain unverified.", digest(args.directory / "capture.jsonl"))
    else:
        if args.receipt.exists():
            parser.error("receipt already exists")
        with tempfile.TemporaryDirectory(dir=args.receipt.resolve().parent) as td:
            capture(args, Path(td))
            evaluate(Path(td), args.reference, args.reducer, args.receipt)


if __name__ == "__main__":
    main()
