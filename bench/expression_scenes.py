"""Original command-generated expression workloads and decoded layout checks."""
import json
from collections import Counter
from fractions import Fraction

from corpus import expected_plan
from corpus_report import read, require

SCENES = {"rig": (30, "expressions/slider rig + motion blur"),
          "bounds4k": (30, "4k/expressions/text and shape bounds")}
SAMPLES = (3, 15, 27)


def expression(layer, path, text):
    return "prop.setExpression", dict(layer=layer, path=path, expression=text)


def rig():
    from gen import comp, key

    commands = [comp("Main", 1920, 1080, 1),
                ("layer.newSolid", dict(name="Background", color="#102030")),
                ("layer.newNull", dict(name="Rig"))]
    # Each row of the board slides against its neighbours. Flat intervals
    # surround the three measurement frames on both sides of the shutter.
    for index, values in enumerate(((-44, 44), (60, 120)), 1):
        commands.append(("effect.apply", dict(layer="Rig", effect="ec.control.slider")))
        for t, state in ((0, 0), (.2, 0), (.4, 1), (.6, 1), (.8, 0), (1, 0)):
            cmd, params = key(f"effects/#{index}/slider", t, values[state])
            commands.append((cmd, dict(params, layer="Rig")))
    for row in range(6):
        for col in range(8):
            name = f"Tile {row+1}-{col+1}"
            sign = "-" if row % 2 else "+"
            commands += [
                ("layer.newShape", dict(name=name, kind="rect", size=[100, 72],
                                        position=[120 + 240 * col, 90 + 180 * row],
                                        fill="#ffce68" if row % 2 else "#c6f6ff")),
                expression(name, "transform/position",
                           f'[value[0] {sign} thisComp.layer("Rig").effect(1)("Slider").value, value[1], 0]'),
                expression(name, "transform/scale",
                           'var s = thisComp.layer("Rig").effect(2)("Slider").value; [s, s, 100]'),
                ("layer.setSwitch", dict(layer=name, switch="motionBlur", value=True)),
            ]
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


def generate(census, scene):
    plan = expected_plan(scene)
    commands = rig() if scene == "rig" else bounds()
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
    if scene == "rig":
        tiles = [layer for layer in item["layers"] if layer["name"].startswith("Tile ")]
        require(item["enable_motion_blur"] and len(tiles) == 48 and
                all(layer["switches"]["motion_blur"] for layer in tiles), "motion blur disabled")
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


def layout(scene, frame, luma, width):
    def scan(y):
        return list(spans(luma[y * width:(y + 1) * width]))

    if scene == "rig":
        for row in range(6):
            cells = scan(90 + 180 * row)
            require(len(cells) == 8, f"missing tiles at frame {frame}, row {row}")
            shift = (44 if frame == 15 else -44) * (-1 if row % 2 else 1)
            for col, (left, right) in enumerate(cells):
                require(abs((left + right) / 2 - (120 + col * 240 + shift)) < 6,
                        f"wrong rig position at frame {frame}, tile {row}/{col}")
                require(abs(right - left - (120 if frame == 15 else 60)) < 6,
                        f"wrong rig scale at frame {frame}, tile {row}/{col}")
        return cells[0][1] - cells[0][0]

    parts = scan(1270)
    require(len(parts) == 3, f"missing plate or markers at frame {frame}")
    left, plate, right = parts
    require(abs((plate[0] + plate[1]) / 2 - 1920) < 6 and
            abs(plate[0] - left[1] - 60) < 8 and abs(right[0] - plate[1] - 60) < 8,
            f"stale shape bounds at frame {frame}")
    return plate[1] - plate[0]


def verify_receipt(receipt):
    require(receipt.get("sample_frames") == list(SAMPLES), "missing expression samples")
    start, peak, end = receipt["sample_widths"]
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
            widths = []
            for frame in SAMPLES:
                plane = census.sample("-i", path / "movie.mp4", "-vf", f"select='eq(n,{frame})',extractplanes=y")
                require(len(plane) == plan["width"] * plan["height"], "missing decoded luma")
                widths.append(layout(scene, frame, plane, plan["width"]))
            result["sample_frames"] = list(SAMPLES)
            result["sample_widths"] = widths
        return result

    census.plan_for, census.check_output = plan_for, check
