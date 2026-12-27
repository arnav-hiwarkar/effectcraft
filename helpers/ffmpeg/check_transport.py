"""Operator-run transport checks on generated pictures, never BD evidence."""

import argparse
import hashlib
import json
import os
import selectors
import socket
import struct
import subprocess
import tempfile
import time


def pictures(w, h, count):
    # A/B slot baselines, a moving luma band, chroma-only changes and
    # complete repeats. Put edits across row boundaries and a key deadline.
    for i in range(count):
        phase = (i // 2) % 5
        y = bytearray([64 + 96 * (i % 2)]) * (w * h)
        start = (h // 3 + 2 * min(phase, 2)) * w - 5
        y[start:start + 3 * w] = bytes([205]) * (3 * w)
        u = bytearray([112 + 32 * (i % 2)]) * (w * h // 4)
        v = bytearray([144 - 32 * (i % 2)]) * (w * h // 4)
        if phase >= 3:
            u[w - 3:2 * w] = bytes([172]) * (w + 3)
            v[-w:] = bytes([90]) * w
        yield bytes(y), bytes(u), bytes(v)


def recipe(exe, w, h, fps):
    columns = int(w >= 1280) + int(w >= 2560)
    args = f"""-nostdin -xerror -v error -f rawvideo -pixel_format yuv420p -video_size {w}x{h}
        -framerate {fps} -threads 1 -probesize 32 -analyzeduration 1 -fpsprobesize 0
        -filter_threads 1 -color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv -i pipe:0 -map 0:v:0 -fps_mode passthrough
        -c:v libaom-av1 -usage realtime -cpu-used 8 -lag-in-frames 0 -row-mt 1
        -tile-columns {columns} -threads 2 -b:v 2000000 -minrate 2000000 -maxrate 2000000
        -bufsize 2000000 -g 8 -color_primaries bt709 -color_trc bt709 -colorspace bt709
        -color_range tv -aom-params color-primaries=bt709:transfer-characteristics=bt709:matrix-coefficients=bt709
        -flush_packets 1 -f ivf pipe:1""".split()
    return [exe, *args]


def check_credit(exe, w, h):
    # A short disposable trial closes stdin. That cannot detect a demuxer
    # waiting for a 33rd picture while the host waits for its first packet.
    cmd = recipe(exe, w, h, "120/1")
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            env={"LC_ALL": "C"}, cwd="/", bufsize=0)
    pending = memoryview(bytes([128]) * (w * h * 3 // 2 * 32))
    data = bytearray()
    deadline = time.monotonic() + 10
    try:
        with selectors.DefaultSelector() as poll:
            os.set_blocking(proc.stdin.fileno(), False)
            poll.register(proc.stdin, selectors.EVENT_WRITE)
            poll.register(proc.stdout, selectors.EVENT_READ)
            while True:
                ready = poll.select(max(0, deadline - time.monotonic()))
                if not ready or time.monotonic() >= deadline:
                    raise TimeoutError(f"{w}x{h} exhausted picture credit without a complete packet")
                for key, _ in ready:
                    if key.fileobj is proc.stdin:
                        sent = os.write(proc.stdin.fileno(), pending[:4096])
                        pending = pending[sent:]
                        if not pending:
                            poll.unregister(proc.stdin)
                    else:
                        chunk = os.read(proc.stdout.fileno(), 65536)
                        if not chunk:
                            raise EOFError("FFmpeg exited before the first packet")
                        data.extend(chunk)
                if len(data) >= 44:
                    size, pts = struct.unpack_from("<IQ", data, 32)
                    assert data[:4] == b"DKIF" and 0 < size <= 16 << 20 and pts == 0
                    if len(data) >= 44 + size:
                        print(f"{w}x{h} 120 fps delivered a packet within 32 credits before EOF")
                        return
    finally:
        proc.kill()
        proc.wait()
        proc.stdin.close()
        proc.stdout.close()


def validate_ivf(data, w, h, count):
    header = struct.unpack_from("<4sHH4sHHIIII", data)
    assert header[:8] == (b"DKIF", 0, 32, b"AV01", w, h, 30000, 1001)
    assert header[8] in (0, count, 0xffffffff)
    pos = 32
    for i in range(count):
        size, pts = struct.unpack_from("<IQ", data, pos)
        assert 0 < size <= 16 << 20 and pts == i
        pos += 12 + size
    assert pos == len(data)


def check_fragmented(exe, probe):
    # Force short nonblocking writes. Delay the first read, then split even
    # the IVF lengths and timestamps. Keep draining after closing stdin.
    w, h, count = 320, 180, 12
    raw = b"".join(b"".join(frame) for frame in pictures(w, h, count))
    cmd = recipe(exe, w, h, "30000/1001")
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            env={"LC_ALL": "C"}, cwd="/", bufsize=0, pipesize=4096)
    pending = memoryview(raw)
    data = bytearray()
    short = 0
    deadline = time.monotonic() + 30
    try:
        with selectors.DefaultSelector() as poll:
            os.set_blocking(proc.stdin.fileno(), False)
            poll.register(proc.stdin, selectors.EVENT_WRITE)
            poll.register(proc.stdout, selectors.EVENT_READ)
            while poll.get_map():
                ready = poll.select(max(0, deadline - time.monotonic()))
                if not ready or time.monotonic() >= deadline:
                    raise TimeoutError("fragmented pipe stalled")
                for key, _ in ready:
                    if key.fileobj is proc.stdin:
                        n = os.write(proc.stdin.fileno(), pending)
                        assert n > 0
                        short += n < len(pending)
                        pending = pending[n:]
                        if not pending:
                            poll.unregister(proc.stdin)
                            proc.stdin.close()
                    else:
                        if not data:
                            time.sleep(0.06)
                        chunk = os.read(proc.stdout.fileno(), 7)
                        if not chunk:
                            poll.unregister(proc.stdout)
                        data.extend(chunk)
        assert short and not pending and proc.wait(timeout=5) == 0
    finally:
        proc.kill()
        proc.wait()
        proc.stdin.close()
        proc.stdout.close()
    validate_ivf(data, w, h, count)
    print(f"fragmented pipe short_writes={short} decoded", decode(exe, probe, data, w, h, count))
    check_bad_timing(exe, probe, data, w, h, count)

    def truncated(cut):
        result = subprocess.run(cmd, input=raw[:-cut], capture_output=True,
                                env={"LC_ALL": "C"}, cwd="/", timeout=30)
        print(f"missing input bytes={cut} exit={result.returncode}")
        return result

    assert truncated(1).returncode != 0, "FFmpeg silently dropped a partial raw picture"
    # A whole missing picture is indistinguishable from normal EOF to the
    # encoder. Only the host knows the promised count.
    short_movie = truncated(w * h * 3 // 2)
    assert short_movie.returncode == 0
    validate_ivf(short_movie.stdout, w, h, count - 1)
    for broken in (data[:-1], data + b"\x00", short_movie.stdout):
        try:
            validate_ivf(broken, w, h, count)
        except (AssertionError, struct.error):
            continue
        raise AssertionError("incomplete or trailing IVF output accepted")


def pipe(exe, w, h, count):
    raw = b"".join(b"".join(frame) for frame in pictures(w, h, count))
    cmd = recipe(exe, w, h, "30000/1001")
    start = time.monotonic()
    data = subprocess.run(cmd, input=raw, stdout=subprocess.PIPE, check=True,
                          env={"LC_ALL": "C"}, cwd="/", timeout=60).stdout
    elapsed = time.monotonic() - start
    validate_ivf(data, w, h, count)
    print(f"pipe only {w}x{h} frames={count} bytes={len(data)} wall={elapsed:.4f}s")
    return data


def span(before, after):
    if before is None:
        return 0, after
    if before == after:
        return 0, b""
    start = next(i for i, (a, b) in enumerate(zip(before, after)) if a != b)
    tail = next(i for i, (a, b) in enumerate(zip(reversed(before), reversed(after))) if a != b)
    return start, after[start:len(after) - tail]


def shared(exe, w, h, count, sparse):
    stride = w * h * 3 // 2
    hello = struct.pack("<4s9I", b"FAV1", 8, w, h, 30000, 1001, count, 2000, 8, 2)
    ivf = bytearray(struct.pack("<4sHH4sHHIIII", b"DKIF", 0, 32, b"AV01", w, h, 30000, 1001, count, 0))
    host, child = socket.socketpair()
    with host, child, tempfile.TemporaryFile(dir="/dev/shm") as slots:
        slots.truncate(2 * stride)
        with open(f"/proc/self/fd/{slots.fileno()}", "rb") as ro:
            proc = subprocess.Popen([exe], stdin=ro, stdout=child, env={}, cwd="/")
        child.close()
        host.settimeout(30)

        def exact(n):
            # Read short fragments even when the whole reply is ready.
            data = bytearray(n)
            tail = memoryview(data)
            deadline = time.monotonic() + 30
            while tail:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("FAV1 reply stalled")
                host.settimeout(remaining)
                taken = host.recv_into(tail[:4093 if n > 4096 else 7])
                if not taken:
                    raise EOFError("short FAV1 message")
                tail = tail[taken:]
            host.settimeout(30)
            return bytes(data)

        def command(data):
            # Split within the ordinal and within the final range word.
            for part in (data[:1], data[1:-1], data[-1:]):
                host.sendall(part)

        def payload(limit):
            size, = struct.unpack("<I", exact(4))
            assert 0 < size <= limit
            return exact(size)

        sent = released = received = uploaded = 0
        previous = [None, None]
        frames = iter(pictures(w, h, count))
        try:
            command(hello)
            assert exact(40) == hello
            probe = payload(65536)
            assert probe.removeprefix(b"\x12\0").startswith(b"\x0a")
            while received < count:
                while sent < count and sent - released < 2 and sent - received < 8:
                    slot = sent % 2
                    frame = next(frames)
                    offsets = []
                    base = slot * stride
                    for plane, buf in enumerate(frame):
                        old = previous[slot] if sparse else None
                        offset, part = span(None if old is None else old[plane], buf)
                        if part:
                            assert os.pwrite(slots.fileno(), part, base + offset) == len(part)
                        uploaded += len(part)
                        offsets.extend([offset, len(part)])
                        base += len(buf)
                    previous[slot] = frame
                    command(struct.pack("<7I", sent, *offsets))
                    sent += 1
                kind, index = struct.unpack("<II", exact(8))
                if kind == 0:
                    assert index == released < sent
                    released += 1
                else:
                    assert kind == 1 and index == received < released
                    packet = payload(16 << 20)
                    ivf.extend(struct.pack("<IQ", len(packet), index))
                    ivf.extend(packet)
                    received += 1
            assert struct.unpack("<II", exact(8)) == (2, count)
            assert host.recv(1) == b"" and proc.wait(timeout=5) == 0
            print(f"FAV1 {w}x{h} sparse={sparse} uploaded={uploaded}")
            return bytes(ivf), uploaded
        finally:
            proc.kill()
            proc.wait()


class TimingError(ValueError):
    """The decoder did not report the requested presentation grid."""


def check_bad_timing(ffmpeg, ffprobe, data, w, h, count):
    # Keep every compressed byte. Pixel hashes alone cannot prove the clock.
    wrong_rate = bytearray(data)
    struct.pack_into("<II", wrong_rate, 16, 24, 1)
    shifted = bytearray(data)
    duplicate = bytearray(data)
    pos = 32
    for i in range(count):
        size, pts = struct.unpack_from("<IQ", data, pos)
        struct.pack_into("<Q", shifted, pos + 4, pts + 4)
        if i == 3:
            struct.pack_into("<Q", duplicate, pos + 4, pts - 1)
        pos += 12 + size
    for label, broken in (("wrong rate", wrong_rate), ("shifted origin", shifted), ("duplicate PTS", duplicate)):
        try:
            decode(ffmpeg, ffprobe, broken, w, h, count)
        except TimingError:
            continue
        raise AssertionError(f"decoded timing check accepted {label}")
    print("decoded timing rejected wrong rate, shifted origin and duplicate PTS")


def decode(ffmpeg, ffprobe, data, w, h, count):
    fields = ("stream=width,height,pix_fmt,color_range,color_space,color_transfer,color_primaries,time_base"
              ":frame=key_frame,pts,duration,pkt_duration")
    report = json.loads(subprocess.run([ffprobe, "-v", "error", "-f", "ivf", "-show_entries",
                                       fields, "-of", "json", "pipe:0"], input=data,
                                      capture_output=True, timeout=60, check=True).stdout)
    stream, = report["streams"]
    assert (stream["width"], stream["height"], stream["pix_fmt"], stream["color_range"]) == (w, h, "yuv420p", "tv")
    assert all(stream[k] == "bt709" for k in ("color_space", "color_transfer", "color_primaries"))
    # Use the presented frame timestamps, never synthesized best-effort PTS
    # or IVF's unknown-length sentinel in the stream duration.
    frames = report["frames"]
    if stream.get("time_base") != "1001/30000" or len(frames) != count:
        raise TimingError("wrong decoded time base or picture count")
    for i, frame in enumerate(frames):
        if frame.get("pts") != i or frame.get("duration", frame.get("pkt_duration")) != 1:
            raise TimingError(f"wrong decoded timestamp or duration at frame {i}")
    keys = [i for i, f in enumerate(frames) if f["key_frame"]]
    assert keys[0] == 0 and all(b - a <= 8 for a, b in zip(keys, keys[1:] + [count]))
    raw = subprocess.run([ffmpeg, "-v", "error", "-xerror", "-threads", "2", "-c:v", "libdav1d",
                          "-f", "ivf", "-i", "pipe:0", "-fps_mode", "passthrough", "-threads", "1",
                          "-f", "rawvideo", "pipe:1"],
                         input=data, stdout=subprocess.PIPE, timeout=60, check=True).stdout
    stride = w * h * 3 // 2
    assert len(raw) == count * stride
    # Slot identity is a property of the flat regions. Use a grid of
    # interior samples outside the edits. Report corner error separately,
    # since a lossy encoder can quantize the boundary differently.
    worst_corner = 0
    n = w * h
    for i in range(count):
        for offset, size, value in [(0, n, 64 + 96 * (i % 2)), (n, n // 4, 112 + 32 * (i % 2)),
                                    (n * 5 // 4, n // 4, 144 - 32 * (i % 2))]:
            base = i * stride + offset
            worst_corner = max(worst_corner, abs(raw[base] - value))
            region = raw[base + size // 2:base + 3 * size // 4:max(1, size // 256)]
            assert max(abs(x - value) for x in region) < 12, (i, offset, min(region), max(region), value)
    print("worst decoded upper-left sample error", worst_corner)
    return hashlib.sha256(raw).hexdigest()


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("assertions required")
    parser = argparse.ArgumentParser()
    parser.add_argument("ffmpeg")
    parser.add_argument("ffprobe")
    parser.add_argument("--sidecar")
    args = parser.parse_args()
    for path in filter(None, (args.ffmpeg, args.ffprobe, args.sidecar)):
        if not os.path.isabs(path):
            parser.error("use absolute operator-approved paths")
        with open(path, "rb") as file:
            print(path, hashlib.file_digest(file, "sha256").hexdigest())
    check_fragmented(args.ffmpeg, args.ffprobe)
    for dims in [(64, 64), (320, 180)]:
        check_credit(args.ffmpeg, *dims)
    for case in [(320, 180, 42), (1280, 720, 12), (3840, 2160, 3)]:
        encoded = pipe(args.ffmpeg, *case)
        print("decoded", decode(args.ffmpeg, args.ffprobe, encoded, *case))
        if args.sidecar:
            full, total = shared(args.sidecar, *case, False)
            changed, partial = shared(args.sidecar, *case, True)
            assert partial < total
            assert decode(args.ffmpeg, args.ffprobe, full, *case) == decode(args.ffmpeg, args.ffprobe, changed, *case)
            print("FAV1 full and sparse reconstructions agree")
