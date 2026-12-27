"""Experimental intra cache for planar 10-bit 4:4:4 and opaque alpha bytes."""
import subprocess
import tempfile
import zlib


def pack_alpha(plane):
    """One independent record per frame. Avoid deflate expansion on noisy mattes."""
    if not plane:
        raise ValueError("empty alpha")
    if plane == plane[:1] * len(plane):
        return b"C" + plane[:1]
    compressed = zlib.compress(plane, 1)
    return b"Z" + compressed if len(compressed) < len(plane) else b"R" + plane


def unpack_alpha(record, size):
    tag, payload = record[:1], record[1:]
    if tag == b"C" and len(payload) == 1:
        return payload * size
    if tag == b"R" and len(payload) == size:
        return payload
    if tag == b"Z":
        decoder = zlib.decompressobj()
        data = decoder.decompress(payload, size + 1)
        if decoder.eof and not decoder.unused_data and len(data) == size:
            return data
    raise ValueError("invalid alpha record")


def run(ffmpeg, args, data):
    return subprocess.run([ffmpeg, "-v", "error", "-xerror", "-nostdin", *args],
                          input=data, stdout=subprocess.PIPE, check=True, timeout=180).stdout


def encode(ffmpeg, width, height, color, qp, native=False):
    codec = (["prores_ks", "-profile:v", "4", "-alpha_bits", "0"] if qp is None else
             ["liboapv", "-preset", "fastest", "-qp", str(qp)])
    fmt = "yuva444p10le" if native else "yuv444p10le"
    # APV needs the completed sample description in the MOV header.
    with tempfile.TemporaryDirectory() as root:
        path = root + "/frames.mov"
        run(ffmpeg, ["-f", "rawvideo", "-s", f"{width}x{height}", "-pix_fmt", fmt,
                     "-r", "30", "-threads", "1", "-i", "-", "-c:v", *codec,
                     "-threads", "1", "-movflags", "+faststart", path], color)
        with open(path, "rb") as movie:
            return movie.read()


def decode(ffmpeg, movie, expected, native=False):
    fmt = "yuva444p10le" if native else "yuv444p10le"
    raw = run(ffmpeg, ["-threads", "1", "-i", "-", "-pix_fmt", fmt, "-threads", "1",
                       "-fps_mode", "passthrough", "-f", "rawvideo", "-"], movie)
    if len(raw) != expected:
        raise ValueError("incomplete or extra decoded samples")
    return raw
