# Software encoder evidence

Use the capture tool only in an isolated Linux fork lab with Python 3.11 or newer and a trusted immutable installation. Supply the SHA-256 from an independently reviewed build receipt. Never use an executable supplied by a project. No binaries or libraries are bundled.

    python3 tools/codec_declarations.py SvtAv1EncApp /absolute/path/to/SvtAv1EncApp "$SVT_SHA256"
    python3 tools/codec_declarations.py kvazaar /absolute/path/to/kvazaar "$KVAZAAR_SHA256"
    python3 tools/codec_declarations.py aomenc /absolute/path/to/aomenc "$AOM_SHA256"

Retain the JSON on stdout even when a CLI flag returns nonzero. An exit code of zero means both commands returned zero with nonempty output. Keep the original pin provenance alongside the receipt. The CLI label comes from the caller. Review the actual banners and full raw streams. Option lines are a convenience and may omit multiline or unusual declarations. A printed option can be ignored in a particular rate mode. A missing option does not establish that the library lacks it. The executable digest does not identify dynamically linked libraries. The tool runs the CLI through its open descriptor, with a clean environment and a temporary working directory. It is not a sandbox.

## Admission remains closed

- Record provider, helper and loaded library versions and digests, compile options, effective depth, thread count, tuning, preset, rate mode and applied values separately. Version 2 transport accepts only progressive RGB input for limited Rec.709 8-bit 4:2:0 AV1 MP4 at a requested bitrate. There is no bundled provider. A declaration cannot authorize CRF or native calls.
- SVT is the first 4:2:0 comparison candidate. The [4.0 release notes](https://github.com/AOMediaCodec/SVT-AV1/releases/tag/v4.0.0) document an incompatible API, a higher CRF ceiling and quarter steps. Keep the host's 0–63 scale distinct. For the pinned API, compare boundary and out-of-range behavior, a fractional request and its neighboring integer requests. Require exact readback of accepted controls. Reject silent clamps, truncation and ignored settings. Do not infer the v4 behavior from the archived 1.7.0 banner.
- For each Kvazaar build record its own CLI and library, encoded depth and input depth. Keep the QP plus VAQ experiment separate. Require a declared CRF option, an accepted request, proof the requested mode was applied and explicit refusal of an invalid value before proposing CRF. Neither a [release tag](https://github.com/ultravideo/kvazaar/releases/tag/v2.3.2) nor a development README proves the installed mode.
- Reserve libaom as a quality reference and candidate for explicit 4:4:4, 4:2:2 and 12-bit requests. The present provider path cannot transport these requests. Reject them until the input planes, output profile, mux, receipt and independent decode preserve the requested format. Never silently substitute 4:2:0 or drop alpha.

Use matched whole exports and G1–G6 before provider selection. Keep licensing, packaging, signing and helper failure handling as separate review items. This record grants no permissions and does not select an encoder.
