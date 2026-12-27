#!/usr/bin/env python3
"""Linux research worker. One nvJPEG hardware session per connected pool."""
import ctypes as c
import signal
import struct
import sys

HEADER = struct.Struct("<III")
MAX_BYTES = 64 << 20
MAX_PIXELS = 32 << 20
HARDWARE, RGBI, DEVICE_TO_HOST = 3, 5, 2


class Image(c.Structure):
    _fields_ = [("channel", c.c_void_p * 4), ("pitch", c.c_size_t * 4)]


def check(status):
    if status:
        raise RuntimeError(f"CUDA/nvJPEG status {status}")


class Decoder:
    def __init__(self):
        self.cuda = c.CDLL("libcudart.so")
        self.jpeg = j = c.CDLL("libnvjpeg.so")
        self.handle, self.state, self.stream = (c.c_void_p() for _ in range(3))
        check(j.nvjpegCreateEx(HARDWARE, None, None, 0, c.byref(self.handle)))
        check(j.nvjpegJpegStateCreate(self.handle, c.byref(self.state)))
        check(j.nvjpegJpegStreamCreate(self.handle, c.byref(self.stream)))
        check(j.nvjpegDecodeBatchedInitialize(self.handle, self.state, 1, 1, RGBI))
        self.device = c.c_void_p()
        self.capacity = 0

    def decode(self, data, width, height):
        j, h = self.jpeg, self.handle
        size = c.c_size_t(len(data))
        check(j.nvjpegJpegStreamParseHeader(h, data, size, self.stream))
        unsupported = c.c_int(1)
        check(j.nvjpegDecodeBatchedSupported(h, self.stream, c.byref(unsupported)))
        if unsupported.value:
            return None
        # Check the device decoder's own geometry before giving it storage.
        x, y = c.c_uint(), c.c_uint()
        check(j.nvjpegJpegStreamGetFrameDimensions(self.stream, c.byref(x), c.byref(y)))
        if (x.value, y.value) != (width, height):
            return None
        count = width * height * 3
        if count > self.capacity:
            if self.capacity:
                check(self.cuda.cudaFree(self.device))
            check(self.cuda.cudaMalloc(c.byref(self.device), c.c_size_t(count)))
            self.host = c.create_string_buffer(count)
            self.capacity = count
        image = Image()
        image.channel[0], image.pitch[0] = self.device.value, width * 3
        src = c.c_char_p(data)
        check(j.nvjpegDecodeBatched(h, self.state, c.byref(src), c.byref(size),
                                    c.byref(image), None))
        check(self.cuda.cudaMemcpy(self.host, self.device, c.c_size_t(count), DEVICE_TO_HOST))
        return memoryview(self.host).cast("B")[:count]


def serve(decoder, reader, writer):
    while header := reader.read(HEADER.size):
        signal.alarm(20)
        size, width, height = HEADER.unpack(header)
        if not (0 < size <= MAX_BYTES and 0 < width * height <= MAX_PIXELS):
            raise ValueError("invalid request")
        data = reader.read(size)
        if len(data) != size:
            raise EOFError("short JPEG")
        pixels = decoder.decode(data, width, height)
        if pixels is None:
            writer.write(b"\x00")
        else:
            if len(pixels) != width * height * 3:
                raise ValueError("invalid RGB size")
            writer.write(b"\x01")
            writer.write(pixels)
        writer.flush()
        signal.alarm(0)


if __name__ == "__main__":
    try:
        serve(Decoder(), sys.stdin.buffer, sys.stdout.buffer)
    except (OSError, RuntimeError, AttributeError, ValueError, EOFError, struct.error) as error:
        sys.exit(f"nvJPEG worker unavailable: {error}")
