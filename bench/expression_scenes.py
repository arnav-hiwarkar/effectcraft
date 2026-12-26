"""Original command-generated expression workloads and decoded layout checks."""
import json
import subprocess
from collections import Counter
from fractions import Fraction

from corpus import expected_plan
from corpus_report import read, require

EXPRESSION_SCENES = {"rig": (30, "expressions/50 tiles + motion blur"),
                     "rigkeys": (30, "control/50 keyed tiles + motion blur"),
                     "bounds4k": (30, "4k/expressions/text and shape bounds")}
SCENES = EXPRESSION_SCENES | {"rigsharp": (30, "control/50 keyed tiles"),
                              "rigmatte": (30, "alpha matte/50 keyed tiles"),
                              "rigmattemb": (30, "alpha matte/50 keyed tiles + motion blur")}
RIGS = ("rig", "rigkeys", "rigsharp", "rigmatte", "rigmattemb")
MATTED = ("rigmatte", "rigmattemb")
BLURRED = ("rig", "rigkeys", "rigmattemb")
SAMPLES = (3, 9, 15, 27)
TILE_ROWS = tuple(range(108, 1080, 216))
TITLE_ROWS = range(930, 1271)


def expression(layer, path, text):
    return "prop.setExpression", dict(layer=layer, path=path, expression=text)


def rig(scene):
    from gen import comp, key

    commands = [comp("Main", 1920, 1080, 1),
                ("layer.newSolid", dict(name="Background", color="#102030")),
                ("layer.newNull", dict(name="Rig"))]
    # The keyed control keeps both sliders but animates the transforms
    # directly. The shutter lies inside a ramp at frame 9, a hold elsewhere
    # in the sample set. The outer tiles stay inside the picture throughout.
    poses = ((0, -32, 60), (.2, -32, 60), (.4, 32, 120),
             (.6, 32, 120), (.8, -32, 60), (1, -32, 60))
    for index in (1, 2):
        commands.append(("effect.apply", dict(layer="Rig", effect="ec.control.slider")))
        for pose in poses:
            cmd, params = key(f"effects/#{index}/slider", pose[0], pose[index])
            commands.append((cmd, dict(params, layer="Rig")))
    for row in range(5):
        for col in range(10):
            name = f"Tile {row+1}-{col+1}"
            x, y = 96 + 192 * col, 108 + 216 * row
            color = "#ffce68" if row % 2 else "#c6f6ff"
            # Each opaque fill covers the tile's entire shutter sweep (at
            # most 184 x 87), so only the moving alpha determines coverage.
            if scene in MATTED:
                commands.append(("layer.newShape", dict(name="Fill " + name, kind="rect", size=[190, 120],
                                                         position=[x, y], fill=color)))
            commands.append(("layer.newShape", dict(name=name, kind="rect", size=[100, 72],
                                                     position=[x, y], fill=color)))
            if scene != "rig":
                for t, shift, scale in poses:
                    centre = x - shift if row % 2 else x + shift
                    commands += [key("transform/position", t, [centre, y, 0]),
                                 key("transform/scale", t, [scale, scale, 100])]
            else:
                sign = "-" if row % 2 else "+"
                commands += [
                    expression(name, "transform/position",
                               f'[value[0] {sign} thisComp.layer("Rig").effect(1)("Slider").value, value[1], 0]'),
                    expression(name, "transform/scale",
                               'var s = thisComp.layer("Rig").effect(2)("Slider").value; [s, s, 100]'),
                ]
            commands.append(("layer.setSwitch", dict(layer=name, switch="motionBlur", value=scene in BLURRED)))
            if scene in MATTED:
                commands.append(("layer.setTrackMatte", dict(layer="Fill " + name, matte=name, kind="alpha")))
    return commands + [("comp.setSwitch", dict(switch="motionBlur", value=True))]


def bounds():
    from gen import comp, key

    # Build in paint order, then attach expressions once all references exist.
    commands = [comp("Main", 3840, 2160, 1),
                ("layer.newSolid", dict(name="Background", color="#102030")),
                ("layer.newShape", dict(name="Plate", kind="rect", size=[400, 480],
                                        position=[1920, 1080], fill="#fff2d8")),
                ("layer.newText", dict(name="Headline", text="LIVE", size=168,
                                       position=[1920, 1135], fill="#102030")),
                key("text/sourceText", 0, "LIVE"),
                key("text/sourceText", .3, "NORTHERN LIGHTS"),
                key("text/sourceText", .7, "LIVE"),
                expression("Plate", "contents/#1/contents/#1/size",
                           'var r = thisComp.layer("Headline").sourceRectAtTime(time); [r.width + 240, 480]')]
    for name, sign in (("Left", "-"), ("Right", "+")):
        commands += [
            ("layer.newShape", dict(name=name, kind="rect", size=[40, 480],
                                    position=[1920, 1080], fill="#ffce68")),
            expression(name, "transform/position",
                       'var r = thisComp.layer("Plate").sourceRectAtTime(time); '
                       f'[1920 {sign} (r.width / 2 + 80), 1080, 0]'),
        ]
    return commands


def enabled(node):
    expr = node.get("expr")
    if expr and expr["enabled"]:
        yield expr["text"]
    for child in node.get("children", []):
        yield from enabled(child)


def verify_rig(scene, item):
    layers = {layer["name"]: layer for layer in item["layers"]}
    tiles = [name for name in layers if name.startswith("Tile ")]
    require(item["enable_motion_blur"] and item["shutter_angle"] > 0 and len(tiles) == 50,
            "wrong rig size or shutter")
    for name in tiles:
        tile = layers[name]
        require(tile["switches"]["motion_blur"] == (scene in BLURRED), "wrong tile blur")
        require(tile["switches"]["video"] == (scene not in MATTED), "wrong tile visibility")
        if scene in MATTED:
            fill = layers["Fill " + name]
            require(fill["switches"]["video"] and
                    fill["track_matte"] == {"layer": tile["id"], "kind": "Alpha"}, "wrong tile matte")


def generate(census, scene):
    plan = expected_plan(scene)
    commands = rig(scene) if scene in RIGS else bounds()
    args = census.PROJ / f"{scene}.args"
    args.write_text("".join(f"{cmd}\n{json.dumps(params)}\n" for cmd, params in commands))
    project = census.PROJ / f"{scene}.ecproj"
    census.invoke(census.BASE, "--empty", "run", "--args-file", args, "--save-as", project)
    item, = [v["kind"] for v in read(project)["items"].values() if v["name"] == plan["comp"]]
    rate = item["frame_rate"]
    fps = Fraction(rate["num"], rate["den"])
    require([item["width"], item["height"]] == plan["requested"] and fps == Fraction(plan["fps"])
            and item["duration"] * fps == plan["frames"] * 254016000000, "wrong expression project")
    actual = Counter((layer["name"], text) for layer in item["layers"] for text in enabled(layer["props"]))
    expected = Counter((p["layer"], p["expression"]) for cmd, p in commands if cmd == "prop.setExpression")
    require(actual == expected, "missing, disabled or misplaced expression")
    if scene in RIGS:
        verify_rig(scene, item)
    return plan


def spans(line):
    # Only scan flat, high-contrast bands well outside glyphs. Ignore isolated
    # compression noise and tolerate several pixels of edge rounding.
    start = None
    for x, y in enumerate(line + b"\0"):
        if y >= 128 and start is None:
            start = x
        elif y < 128 and start is not None:
            if x - start >= 12:
                yield start, x
            start = None


def layout(scene, frame, luma, width, rows=None):
    def line(y):
        offset = (rows.index(y) if rows is not None else y) * width
        return luma[offset:offset + width]

    def scan(y):
        return list(spans(bytes(line(y))))

    if scene in RIGS:
        delta, size = {3: (-32, 60), 9: (0, 90), 15: (32, 120), 27: (-32, 60)}[frame]
        for row, y in enumerate(TILE_ROWS):
            cells = scan(y)
            require(len(cells) == 10, f"missing tiles at frame {frame}, row {row}")
            shift = delta * (-1 if row % 2 else 1)
            for col, (left, right) in enumerate(cells):
                require(abs((left + right) / 2 - (96 + col * 192 + shift)) < 6,
                        f"wrong rig position at frame {frame}, tile {row}/{col}")
                require(abs(right - left - size) < 6,
                        f"wrong rig scale at frame {frame}, tile {row}/{col}")
        return cells[0][1] - cells[0][0]

    parts = scan(1270)
    require(len(parts) == 3, f"missing plate or markers at frame {frame}")
    left, plate, right = parts
    require(abs((plate[0] + plate[1]) / 2 - 1920) < 6 and
            abs(plate[0] - left[1] - 60) < 8 and abs(right[0] - plate[1] - 60) < 8,
            f"stale shape bounds at frame {frame}")
    # The glyphs define the box. Reject an empty or stale headline even if
    # the plate and both markers happen to trace the expected animation.
    ink = [x for band in map(line, range(930, 1220, 3))
           for x in range(plate[0] + 32, plate[1] - 32, 3) if band[x] < 100]
    require(ink and abs((max(ink) - min(ink)) + 240 - (plate[1] - plate[0])) < 48,
            f"headline missing or does not fit plate at frame {frame}")
    return plate[1] - plate[0]


def sampled_widths(scene, width, raw):
    rows = TILE_ROWS if scene in RIGS else TITLE_ROWS
    stride = width * len(rows)
    require(len(raw) == stride * len(SAMPLES), "wrong decoded layout byte count")
    data = memoryview(raw)
    return [layout(scene, frame, data[i * stride:(i + 1) * stride], width, rows)
            for i, frame in enumerate(SAMPLES)]


def read_layout(plan, movie):
    # The full decode and random access check already ran. For the extra
    # geometry oracle preserve original luma values and display order, but
    # never ship the unused parts of the canvas across the pipe.
    select = "+".join(f"eq(n,{frame})" for frame in SAMPLES)
    graph = f"[0:v:0]select='{select}',extractplanes=y,"
    if plan["scene"] in RIGS:
        count = len(TILE_ROWS)
        graph += f"split={count}" + "".join(f"[in{i}]" for i in range(count))
        graph += "".join(f";[in{i}]crop=iw:1:0:{y}[row{i}]" for i, y in enumerate(TILE_ROWS))
        graph += ";" + "".join(f"[row{i}]" for i in range(count)) + f"vstack=inputs={count}"
    else:
        graph += f"crop=iw:{len(TITLE_ROWS)}:0:{TITLE_ROWS.start}"
    raw = subprocess.run(
        ["ffmpeg", "-v", "error", "-nostdin", "-xerror", "-i", movie,
         "-filter_complex", graph + "[samples]", "-map", "[samples]", "-fps_mode", "passthrough",
         "-pix_fmt", "+gray", "-threads:v", "1", "-f", "rawvideo", "-"],
        check=True, timeout=90, stdout=subprocess.PIPE,
    ).stdout
    return sampled_widths(plan["scene"], plan["width"], raw)


def verify_receipt(receipt):
    require(receipt.get("sample_frames") == list(SAMPLES), "missing expression samples")
    start, _, peak, end = receipt["sample_widths"]
    require(0 < start and peak > 1.5 * start and abs(end - start) < 6,
            "expression did not expand and return")


def install(census):
    # Keep the pinned controls and independent full decode on every scene.
    generate_original, check_original = census.plan_for, census.check_output

    def plan_for(scene):
        return generate(census, scene) if scene in SCENES else generate_original(scene)

    def check(plan, path):
        result = check_original(plan, path)
        scene = plan["scene"]
        if scene in SCENES:
            result["sample_frames"] = list(SAMPLES)
            result["sample_widths"] = read_layout(plan, path / "movie.mp4")
        return result

    census.plan_for, census.check_output = plan_for, check
