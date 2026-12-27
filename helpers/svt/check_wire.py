"""Live SVT 4.0.0 protocol and reconstruction check. No project or media files."""

import json
import os
import re
import socket
import struct
import subprocess
import sys
import tempfile


def sentinels(i):
    # Different values two pictures apart expose premature reuse of either slot.
    return [(32, 80, 160), (210, 176, 64), (105, 144, 192)][i % 3]


def sequence(packet):
    # Restrict this oracle to SVT's short, size-prefixed sequence OBU.
    data = packet.removeprefix(b"\x12\0")
    assert data[0] == 10 and 0 < data[1] < 128 and len(data) > data[1] + 2
    return data[:data[1] + 2]


def settings(log, preset, vq):
    configs = re.findall(rb"preset / tune / pred struct\s*:\s*(\d+) / ([^/\n]+) / low delay", log)
    if [p for p, _ in configs] != [str(preset).encode()] * 2:
        raise ValueError(f"missing or changed trial/live preset or prediction structure {configs!r}")
    if vq:
        if any(t.strip().lower() not in (b"vq", b"visual quality", b"0") for _, t in configs):
            raise ValueError(f"trial or live VQ tune overridden {configs!r}")
        if re.search(rb"(?:error|warn|ignor|forc|disabl|unsupported).*?(?:tune|variance)|(?:tune|variance).*?(?:ignor|forc|disabl|unsupported)", log, re.I):
            raise ValueError("tune or variance boost override in SVT diagnostics")


def encode(exe, slots, width, height, frames, preset, pattern=None, reuse=False, bands=False, samples=None, vq=False):
    pixels = width * height
    stride = pixels * 3 // 2
    hello = struct.pack("<4s9I", b"SVQ1" if vq else b"SVT1", preset, width, height, 30000, 1001, frames, 1500, 8, 1)
    host, child = socket.socketpair()
    with host, child, tempfile.TemporaryFile(dir="/dev/shm") as ring, tempfile.TemporaryFile() as log:
        ring.truncate(slots * stride)
        with open(f"/proc/self/fd/{ring.fileno()}", "rb") as reader:
            proc = subprocess.Popen([exe], stdin=reader, stdout=child, stderr=log, env={})
        child.close()
        host.settimeout(30)

        def exact(n):
            result = bytearray()
            while len(result) < n:
                chunk = host.recv(n - len(result))
                if not chunk:
                    raise EOFError("partial SVT reply")
                result.extend(chunk)
            return bytes(result)

        def payload(limit):
            size, = struct.unpack("<I", exact(4))
            assert 0 < size <= limit
            return exact(size)

        try:
            host.sendall(hello)
            assert exact(len(hello)) == hello
            header = sequence(payload(4096))
            sent = released = writes = uploaded = 0
            packets = []
            while True:
                while sent < frames and sent - released < 2 and sent - len(packets) < 8:
                    pose = sent if pattern is None else pattern[sent]
                    fresh = not reuse or sent < slots or pose != pattern[sent - slots]
                    if fresh or bands:
                        offset = sent % slots * stride
                        for plane, (value, count) in enumerate(zip(sentinels(pose), [pixels, pixels // 4, pixels // 4])):
                            start = 0
                            if bands:
                                # Independent known support, without the Rust block scanner.
                                # Move a strip inside a fixed band and erase its previous pose.
                                row = width if plane == 0 else width // 2
                                start = (32 if plane == 0 else 16) * row
                                step = (4 if plane == 0 else 2) * row
                                part = bytearray([value]) * (step * 4)
                                pos = sent % 4 * step
                                part[pos:pos + step] = bytes([sentinels(2)[plane]]) * step
                                if fresh:
                                    whole = bytearray([value]) * count
                                    whole[start:start + len(part)] = part
                                    part, start = whole, 0
                            else:
                                part = bytes([value]) * count
                            if os.pwrite(ring.fileno(), part, offset + start) != len(part):
                                raise OSError("short slot write")
                            uploaded += len(part)
                            offset += count
                        writes += 1
                    host.sendall(struct.pack("<I", sent))
                    sent += 1
                kind, index = struct.unpack("<II", exact(8))
                if kind == 0:
                    assert index == released < sent
                    released += 1
                elif kind == 1:
                    assert index == len(packets) < released
                    packet = payload(16 << 20)
                    if index % 8 == 0:
                        assert sequence(packet) == header, "open and in-band sequences differ"
                    packets.append(packet)
                else:
                    assert kind == 2 and index == released == len(packets) == frames
                    assert host.recv(1) == b"" and proc.wait(timeout=5) == 0
                    break
            log.seek(0)
            settings(log.read(), preset, vq)
            if bands and reuse:
                assert slots * stride < uploaded < frames * stride
            if samples is not None:
                samples.extend(packets)
            return b"".join(packets), writes
        finally:
            proc.kill()
            proc.wait()


def decoded(data, width, height, frames, pattern=None):
    info = subprocess.run(
        ["ffprobe", "-v", "error", "-f", "obu", "-show_entries",
         "stream=width,height,pix_fmt,color_range,color_space,color_transfer,color_primaries:frame=key_frame",
         "-of", "json", "-"], input=data, capture_output=True, check=True, timeout=30)
    report = json.loads(info.stdout)
    assert [f["key_frame"] for f in report["frames"]] == [int(i % 8 == 0) for i in range(frames)]
    stream, = report["streams"]
    assert (stream["width"], stream["height"], stream["pix_fmt"], stream["color_range"]) == (width, height, "yuv420p", "tv")
    assert all(stream[key] == "bt709" for key in ("color_space", "color_primaries", "color_transfer"))
    raw = subprocess.run(
        ["ffmpeg", "-v", "error", "-xerror", "-threads", "2", "-c:v", "libdav1d",
         "-f", "obu", "-i", "-", "-f", "rawvideo", "-"],
        input=data, capture_output=True, check=True, timeout=60).stdout
    n = width * height
    assert len(raw) == frames * n * 3 // 2
    for i in range(frames):
        start = i * n * 3 // 2
        pose = i if pattern is None else pattern[i]
        for value, offset in zip(sentinels(pose), (0, n, n + n // 4)):
            assert abs(raw[start + offset] - value) < 12
    return raw


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("the live checks require Python assertions")
    if len(sys.argv) not in (3, 4) or (len(sys.argv) == 4 and sys.argv[3] != "--vq"):
        sys.exit("usage: check_wire.py ROTATING RETAINED [--vq]")
    vq = len(sys.argv) == 4
    presets = (8, 10) if vq else (4, 6, 8, 10)
    for case in [(320, 180, 18, p) for p in presets] + [(3840, 2160, 3, 10)]:
        w, h, count, rung = case
        rotating, _ = encode(sys.argv[1], 2, *case, vq=vq)
        retained, _ = encode(sys.argv[2], count, *case, vq=vq)
        assert decoded(rotating, w, h, count) == decoded(retained, w, h, count)
        print(f"P{rung} {w}x{h} {count} frames, headers, keys, colour and decoded planes agree", flush=True)

    if vq:
        print("SVQ1 VQ requested and logged. Verify effective variance boost and worker affinity separately.")
        sys.exit(0)

    # Simulate the Rust producer with explicit immutable source identities.
    # Cut on a key and return to A on the last frame after overwriting both slots.
    for pattern in ([0] * 25, [0, 1] * 12 + [0], [0, 1] * 8 + [2] * 8 + [0]):
        args = (sys.argv[1], 2, 320, 180, len(pattern), 8, pattern)
        full, uploads = encode(*args)
        reused, writes = encode(*args, reuse=True)
        assert decoded(full, 320, 180, len(pattern), pattern) == decoded(reused, 320, 180, len(pattern), pattern)
        assert 0 < writes < uploads
        if 2 not in pattern:
            assert writes * 10 <= uploads
        print(f"P8 held input {writes}/{uploads} uploads, decoded planes agree", flush=True)

    # A cut moves both slot baselines at the key. Include the odd tail and
    # compare the whole decoded output, including the erased part of each band.
    pattern = [0, 1] * 4 + [1, 0] * 4 + [1]
    args = (sys.argv[1], 2, 320, 180, len(pattern), 8, pattern)
    full, _ = encode(*args, bands=True)
    patched, _ = encode(*args, bands=True, reuse=True)
    assert decoded(full, 320, 180, len(pattern), pattern) == decoded(patched, 320, 180, len(pattern), pattern)
    print("P8 moving Y/U/V strips across a key, sparse and full uploads decode identically", flush=True)

    # Static delivery reuses the complete closed group. Compare a continuous
    # independent decode with restarting at every key, including all chroma.
    samples = []
    seed, _ = encode(sys.argv[1], 2, 320, 180, 8, 8, [0] * 8, reuse=True, samples=samples)
    one = decoded(seed, 320, 180, 8, [0] * 8)
    assert decoded(seed * 3, 320, 180, 24, [0] * 24) == one * 3
    for n in (1, 3, 7):
        prefix = b"".join(samples[:n])
        tail = decoded(prefix, 320, 180, n, [0] * n)
        assert tail == one[:len(tail)]
        assert decoded(seed * 2 + prefix, 320, 180, 16 + n, [0] * (16 + n)) == one * 2 + tail
    print("P8 static groups decode identically continuously and from sync", flush=True)
