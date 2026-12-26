"""Collect raw --version and --help evidence from one digest-pinned Linux CLI.

This is a fork lab tool, not an application backend or a capability grant.
Use only trusted, immutable installations on an isolated runner.
"""

import argparse
import base64
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import selectors
import signal
import stat
import subprocess
import sys
import tempfile
import time


# Search hints for the installed recipes and the separate quality experiments.
# The raw streams remain authoritative, including on a failed command.
OPTION = re.compile(
    r"^\s*(?:-\w,?\s+)?--(?:crf|qp|vaq|cq-level|bit-depth|input-bitdepth|input-bit-depth|"
    r"input-depth|rc|tbr|target-bitrate|end-usage|bitrate|keyint|kf-max-dist|period|vps-period)(?=[\s=<]|$)"
)


def capture(fd, flag, cwd):
    streams = {"stdout": bytearray(), "stderr": bytearray()}
    deadline = time.monotonic() + 10
    with subprocess.Popen(
        [f"/proc/self/fd/{fd}", flag],
        pass_fds=(fd,),
        start_new_session=True,
        env={"LC_ALL": "C"},
        cwd=cwd,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    ) as process, selectors.DefaultSelector() as selector:
        try:
            selector.register(process.stdout, selectors.EVENT_READ, "stdout")
            selector.register(process.stderr, selectors.EVENT_READ, "stderr")
            while selector.get_map():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("codec declaration timed out")
                for key, _ in selector.select(remaining):
                    block = os.read(key.fd, 16384)
                    if not block:
                        selector.unregister(key.fileobj)
                        continue
                    stream = streams[key.data]
                    if len(stream) + len(block) > 256 * 1024:
                        raise ValueError("codec declaration exceeds 256 KiB per stream")
                    stream.extend(block)
            status = process.wait(timeout=max(0, deadline - time.monotonic()))
        except BaseException:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            raise
    return {
        "flag": flag,
        "exit": status,
        "has_output": any(raw.strip() for raw in streams.values()),
        "streams": {
            name: {
                "bytes": len(raw),
                "sha256": hashlib.sha256(raw).hexdigest(),
                "base64": base64.b64encode(raw).decode("ascii"),
                "option_lines": [
                    line for line in raw.decode("utf-8", errors="replace").splitlines()
                    if flag == "--help" and OPTION.match(line)
                ],
            }
            for name, raw in streams.items()
        },
    }


def fingerprint(binary):
    binary.seek(0)
    info = os.fstat(binary.fileno())
    digest = hashlib.file_digest(binary, "sha256").hexdigest()
    return digest, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def collect(args):
    if sys.platform != "linux" or not args.binary.is_absolute():
        raise ValueError("requires Linux and an absolute path to a trusted encoder CLI")
    if args.binary.name != args.cli:
        raise ValueError("the executable name must match the requested CLI")
    if not re.fullmatch("[0-9a-fA-F]{64}", args.sha256):
        raise ValueError("provide an independently pinned SHA-256 digest")
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(args.binary, flags), "rb") as binary, tempfile.TemporaryDirectory() as cwd:
        # Match the installed software provider's file requirements.
        mode = os.fstat(binary.fileno()).st_mode
        if not stat.S_ISREG(mode) or mode & 0o6022 or not (mode & 0o111):
            raise ValueError("expected a regular executable without set-id or group/world write")
        # file_digest expects blocking I/O. Nonblocking open avoids hanging on a FIFO.
        os.set_blocking(binary.fileno(), True)
        if binary.read(4) != b"\x7fELF":
            raise ValueError("expected a native ELF encoder")
        identity = fingerprint(binary)
        if identity[0] != args.sha256.lower():
            raise ValueError("executable digest does not match the pin")
        records = []
        for flag in ("--version", "--help"):
            records.append(capture(binary.fileno(), flag, cwd))
            if fingerprint(binary) != identity:
                raise ValueError("executable changed during capture")
    return {
        "schema": "codec-declarations-v1",
        "recorded_utc": datetime.now(timezone.utc).isoformat(),
        "recorder_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "system": sys.platform,
        "machine": os.uname().machine,
        "requested_cli": args.cli,
        "expected_sha256": args.sha256.lower(),
        "executable_bytes": identity[1],
        "executable_sha256": identity[0],
        "observations": records,
        "runtime_library": "unverified",
        "rate_control": "unverified",
        "eligible_for_export": False,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", choices=("SvtAv1EncApp", "aomenc", "kvazaar"))
    parser.add_argument("binary", type=Path)
    parser.add_argument("sha256")
    try:
        result = collect(parser.parse_args())
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        parser.error(str(error))
    print(json.dumps(result, ensure_ascii=True, indent=2))
    return int(any(record["exit"] != 0 or not record["has_output"] for record in result["observations"]))


if __name__ == "__main__":
    sys.exit(main())
