"""Linux local transfer screen. No encoder, export speed or conversion claim."""
import argparse
import json
import mmap
import os
import signal
import socket
import statistics
import struct
import tempfile
import time
import zlib


def consume(control, reader, slots, size, count):
    # Both paths touch every byte. The pipe reads into one reusable allocation.
    signal.alarm(60)
    storage = mmap.mmap(slots, 2 * size, access=mmap.ACCESS_READ) if slots is not None else bytearray(size)
    view = memoryview(storage)
    cpu = time.process_time_ns()
    for i in range(count + 1):
        if slots is None:
            off = 0
            while off < size:
                n = os.readv(reader, [view[off:]])
                if not n:
                    raise EOFError("truncated pipe")
                off += n
            frame = view
        else:
            if control.recv(1) != bytes([i % 2]):
                raise ValueError("wrong slot")
            off = (i % 2) * size
            frame = view[off:off + size]
        checksum = zlib.crc32(frame)
        if i == 0:
            cpu = time.process_time_ns()
        control.sendall(struct.pack("<IQ", checksum, time.process_time_ns() - cpu))


def trial(pictures, expected, count, shared):
    size = len(pictures[0])
    tx, rx = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
    reader, writer = os.pipe()
    with tx, rx, tempfile.TemporaryFile(dir="/dev/shm") as file:
        if shared:
            os.posix_fallocate(file.fileno(), 0, 2 * size)
        pid = os.fork()
        if pid == 0:
            tx.close()
            os.close(writer)
            try:
                consume(rx, reader, file.fileno() if shared else None, size, count)
            except BaseException:
                os._exit(1)
            os._exit(0)
        rx.close()
        os.close(reader)
        tx.settimeout(60)
        try:
            for i in range(count + 1):
                # The first transfer warms the process and checks the protocol.
                if i == 1:
                    start, cpu = time.monotonic_ns(), time.process_time_ns()
                data = memoryview(pictures[i % len(pictures)])
                while data:
                    pos = (i % 2) * size + size - len(data)
                    n = os.pwrite(file.fileno(), data, pos) if shared else os.write(writer, data)
                    if not n:
                        raise OSError("short transfer")
                    data = data[n:]
                if shared:
                    tx.sendall(bytes([i % 2]))
                crc, child = struct.unpack("<IQ", tx.recv(12))
                if crc != expected[i % len(pictures)]:
                    raise ValueError("reader saw stale bytes")
            elapsed = time.monotonic_ns() - start
            total = time.process_time_ns() - cpu + child
        finally:
            os.close(writer)
            tx.close()
            _, status = os.waitpid(pid, 0)
        if status:
            raise RuntimeError("reader failed")
        return elapsed / count / 1e6, total / count / 1e6


def screen(size, count, repetitions):
    # Three distinct generations exercise both slots after reuse.
    frames = [bytes([x]) * size for x in (43, 108, 201)]
    expected = list(map(zlib.crc32, frames))
    for i in range(repetitions):
        yield {("shm" if shared else "pipe"): trial(frames, expected, count, shared)
               for shared in (bool(i % 2), not bool(i % 2))}


if __name__ == "__main__":
    args = argparse.ArgumentParser()
    args.add_argument("--frames", type=int, default=8)
    args.add_argument("--repeats", type=int, default=5)
    opts = args.parse_args()
    if opts.frames < 3 or opts.repeats < 1:
        args.error("need at least three measured frames and one repeat")
    for w, h in [(1920, 1080), (3840, 2160)]:
        for fmt, size in [("rgba", w*h*4), ("nv12", w*h*3//2), ("p010le", w*h*3)]:
            rows = list(screen(size, opts.frames, opts.repeats))
            med = {mode: [statistics.median(row[mode][k] for row in rows) for k in range(2)]
                   for mode in ("pipe", "shm")}
            print(json.dumps(dict(width=w, height=h, format=fmt, bytes=size, frames=opts.frames,
                                  units=["wall_ms_per_frame", "combined_cpu_ms_per_frame"],
                                  median=med, runs=rows)), flush=True)
