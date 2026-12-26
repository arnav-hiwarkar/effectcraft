# Hardware media engine — system map

Status: fork prototype (`10wh/hw-fleet`), **off by default, unmeasured on
hardware in this branch**. No setting, environment variable, command or
project field turns hardware encoding on. This page maps what code exists,
where, and what still needs named hardware, licences or a maintainer
decision. Protocol details: [video-helper-protocol.md](video-helper-protocol.md).

## Shape

```
export (safe, unsafe_code=forbid)
  crates/export/src/hardware.rs   whole-request hook, packet checks,
                                  fallback before frame 1 only
  crates/host/src/hardware.rs     helper process per export, install-folder
                                  discovery (never PATH/CWD)
  crates/helper-host/src/video/   protocol v1 wire, slots, timeouts,
                                  cancel, blocklist after 3 stops
        │  JSON lines + exchange file (shm slots, credits)
helper (only place unsafe may live, in named FFI modules)
  helpers/videotoolbox/           real VideoToolbox FFI (macOS), H.264 High /
                                  HEVC Main, bitrate + Quality rate modes,
                                  hardware-required, trial-session probe frame
  helpers/craft-hwencode/         safe system layer shared by all backends:
    caps/plan/rate/reason         whole-plan screening, stated refusals
    vendor                        descriptors, library candidates, rate
                                  mapping per vendor, candidate caps
    probe                         out-of-process probe evidence, cache,
                                  blacklist/backoff, packet framing checks
    negotiate                     Off/Auto/Required, candidate ordering,
                                  receipt (chosen/rejected/fallback),
                                  actual-settings echo verification
    session                       state machine, fallback pre-frame-1 only,
                                  pts/dts/key/delay packet validation
    transport                     shm ring credits/generations, surface
                                  pool validation, in-process transport
    mock                          fault-injection encoder (crash/hang/
                                  garbage/session-limit/wrong-pts)
    manifest                      helper manifest validation, install
                                  paths, signing/packaging notes
    bin/hwencode-probe            one-command probe report (JSON); mock
                                  runs synthetic frames, vendor backends
                                  refuse HelperMissing until run in the
                                  helper on named hardware
```

One backend codebase, two transports: helper process (shipping default,
crash isolation, licence containment) and in-process (fork prototype /
opt-in, zero-copy first). Same `Encoder` trait boundary; only frame
transport differs. Probe is always out-of-process.

## Rules the code enforces

- **Probe, don't trust lists.** Capability means a probe process opened a
  real session with the exact settings and encoded a probe frame whose
  packets parsed, cached by (backend, adapter, driver, helper version,
  plan fingerprint), with blacklist/backoff for crashing device/driver
  pairs. Candidate caps in `vendor::candidate_caps` are generational
  screening bounds, never promises.
- **Negotiate whole-plan or refuse with a stated reason, before frame 1.**
  Auto falls back to the built-in encoder only pre-submission and says
  why; Required refuses the job up front; mid-stream failure aborts and
  preserves the destination. Hardware and software packets never mix.
- **Never silent downgrade.** Depth, chroma, alpha, profile and rate mode
  must match the plan; the helper echoes actual vendor settings and
  `verify_actual` rejects a changed echo. AMF constant quality is CQP and
  is labelled approximate; VA-API must state ICQ vs CQP from driver
  config attributes; VideoToolbox AV1 is refused (decode-only silicon).
- **Rate control is intent, mapped per vendor, never by number.**
  Bitrate+peak, CBR, constant quality and quality-with-cap map to
  VT AverageBitRate/DataRateLimits/Quality, NVENC VBR/CBR/VBR+CQ
  (P4/P6/P7, lookahead, AQ, multipass by quality intent), oneVPL
  VBR/CBR/ICQ/LA-ICQ/QVBR, AMF VBR-peak/CBR/CQP-approximate, VA-API
  VBR/CBR/ICQ-or-CQP/QVBR. Quality intent on VideoToolbox sets the
  `Quality` property and no `AverageBitRate`: squeezing quality through
  a bitrate guess measured −1.17…−4.59 dB at 10.7–17.2× speed, so
  hardware quality mode stays off by default until calibrated.
- **Alpha / 10-bit / 4:4:4 are plan fields, not surprises.** Alpha only
  via VideoToolbox HEVC-alpha or ProRes 4444; 4:4:4 only NVENC or
  ProRes; 10-bit H.264 only recent NVENC. Everything else refuses with
  a reason and Auto uses software.
- **Bounded memory, retained until ack.** Shm ring slots are
  credit-bounded (≤8 slots, ≤256 MiB) with generation counters so early
  recycle/double-release is an error; surface pools validate adapter,
  format vs depth/chroma/alpha, and byte budget before use.
- **Cancel/crash/blacklist.** Protocol v1 host code times out per frame,
  kills a hung helper, drops its exchange file, and blocks a helper
  after 3 stops; the probe blacklist adds per-device/driver backoff.

## Backends: what is real, what is logic, what is missing

| Backend | FFI session code | Safe logic (this branch) | Still needs |
|---|---|---|---|
| VideoToolbox | yes, `helpers/videotoolbox` (H.264/HEVC 8-bit 4:2:0; Quality rate mode added, protocol still bitrate-only) | caps/rate/probe/negotiate/session | Mac run: Main10/P010, HEVC-alpha, ProRes, quality calibration, sustained fps |
| NVENC | **no** | descriptor, rate mapping, candidate caps, session/probe logic | `ffi_nvenc` module (dynamic load, caps query, session), AnayPC-class NVIDIA run, SDK licence confirmation for hand-written ABI |
| AMF | **no** | descriptor, property mapping with approximate-CQP disclosure | `ffi_amf` module with property read-back, AMD machine run |
| QSV/oneVPL | **no** | descriptor, ICQ/LA-ICQ/QVBR mapping, low-power entrypoint | `ffi_onevpl` module, Intel machine run |
| VAAPI | **no** | descriptor, entrypoint/rate-mode truth logic, render-node matching rule | `ffi_vaapi` module, Intel/AMD Linux run |
| Mock | synthetic | fault injection through the real session/negotiation path | — |

Writing the four missing FFI modules without the hardware to run them
would be unverifiable code presented as support; the trait, config
translation, probe and validation around them are done so each module is
only "execute these settings, echo what the driver applied".

## Packaging and signing (notes, not done)

`manifest::SIGNING_NOTES` carries the checklist: macOS inside-out
signing, hardened runtime, notarization, sandbox-inherit entitlements
for a helper in `Contents/Helpers`; Windows per-binary signing and
SmartScreen reputation; Linux `/dev/dri` access including Flatpak device
permissions; vendor licence containment via hand-written ABI declarations
and runtime loading of system libraries (no SDK headers redistributed).
Who owns, signs and releases the helper is still a maintainer decision,
as are patent-pool advice and the NVIDIA SDK licence confirmation.

## Export hook wiring

The hook exists and is tested against a stand-in helper
(`crates/export/src/hardware.rs`, `JobOptions::hardware`), the host runs
one helper process per export and can now discover an installed helper
(`crates/host/src/hardware.rs::installed_helper_path`), and the render
log/result already carry which encoder ran or why it declined. What does
not exist: a user setting (Off/Auto/Required) and consent flow reaching
the hook, protocol v2 on the wire (10-bit, alpha, quality intent,
receipt), and any shipped helper binary. Until those land, hardware
encoding cannot be turned on by a user, by design.
