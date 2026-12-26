# Expected frame counts and timing are independent of both encoders.
from fractions import Fraction
SCENES = dict(demo=60, title=180, cards=90, moving=60, footage=60,
              smoke=30, three=30, mattes=30, mblur=30, moving4k=18)
CODECS = ("h264", "hevc")

def spec(scene):
    width, height = (3840, 2160) if scene.endswith("4k") else (1920, 1080)
    fps = Fraction(30000, 1001) if scene == "demo" else Fraction(30)
    return width, height, fps, SCENES[scene]
