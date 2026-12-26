# Comparing an installed encoder with its build receipt

Use the recorder in an isolated Linux lab with Python 3.11 or newer, procfs
and a trusted, immutable installation. Supply the executable's SHA-256
from an independently reviewed build receipt. Keep that receipt with the
JSON. A hash calculated from the candidate alone cannot establish its origin.

| CLI name | Export provider | MP4 codec |
| --- | --- | --- |
| SvtAv1EncApp | svt-av1 | AV1 |
| aomenc | aom-av1 | AV1 |
| kvazaar | kvazaar | HEVC |

For example, given a reviewed pin in `SVT_SHA256`, capture the declarations
for the same file used by the [installed software encoder](opus-software.md).

```sh
python3 tools/codec_declarations.py SvtAv1EncApp /opt/svt/bin/SvtAv1EncApp "$SVT_SHA256" > svt.json
```

1. Require a successful capture. The recorder checks the file name, native
   executable and pin before launch. It runs `--version` and `--help` on
   the open descriptor, with a temporary working directory and closed input.
   Each command has 10 seconds and 256 KiB per output stream. A nonzero
   exit or empty response fails capture. Keep any emitted JSON for diagnosis.
2. Review the banner and raw stdout and stderr separately. The CLI name is
   supplied by the caller. The option list only highlights possible matches.
   A flag can be undocumented, disabled or ignored in the chosen rate mode.
   The recorder runs trusted code and provides no sandbox.
3. For the export, use the same independently sourced pin, for example
   `--video-helper "svt-av1@sha256:${SVT_SHA256}=/opt/svt/bin/SvtAv1EncApp"`.
   Require the requested provider, a successful complete export and a
   `pinned` log entry whose full digest matches both `expected_sha256` and
   `executable_sha256`. Exclude fallback and `not pinned` runs from pinned
   comparisons. Retain the recorder digest, platform and machine as context.

Even a matching executable can load a different library. Record the loaded
library's identity and effective controls separately. This tool never enables
a provider or changes its trial, accepted formats or quality settings.
