# Windows hardware adapter

The hypothesis is that the same native hardware bridge can serve NVENC, AMF and
QSV on Windows when a trusted executable supports their hardware encoders.
The Windows route uses these APIs directly through the operator's executable.
It does not select a Media Foundation transform. All behavior is unmeasured.

A software-capable QSV session or a driver silently choosing another depth
would make a successful process launch insufficient. Require a hardware QSV
device backed by D3D11, disable implicit conversion, and use the existing live
picture and forced IDR probe, SPS and packet validation. A process failure
after submission ends staging. Require a local, absolute executable path and
keep its read handle open without write or delete sharing until the process
has started. The operator must trust the installation directory, its parents,
dependencies and drivers. An executable header is not an authenticity check.

Use an absolute path to hwencode-provider.exe in the video helper setting.
Set EFFECTCRAFT_HW_FFMPEG to the absolute path of a trusted ffmpeg.exe and
EFFECTCRAFT_HW_PROVIDER to nvenc, amf or qsv. EFFECTCRAFT_HW_RATE accepts vbr
or cbr. The Linux DRM device selection does not apply. No binaries are bundled.
The provider still copies through file and pipes.

Later reject if Windows returns a software session, wrong header, broken
seek, stale exchange bytes, incomplete drain, leaked worker, failure to
preserve an old destination, or lower quality at matched size. Cover all
three encoders and profiles, including cancellation during backpressure,
unsupported hardware, and paths containing spaces. No build or execution.
