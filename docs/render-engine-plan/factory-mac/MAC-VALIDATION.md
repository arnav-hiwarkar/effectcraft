# Arnav’s physical Mac validation pack

Run locally only when a device result is missing. No SSH, pushes, CI, installs into the app or changes to defaults. Use setup and the runner once, then **only the requested section**. Skip stock unless measuring against v0.27.1. Skip repeat unless investigating Mac cache behaviour. [Linux already covered the tiny edit](findings/restart-252.md). Keep [requirements](REQUIREMENTS.md) and [plan](FINAL-PLAN.md) on HOLD for unmeasured rows.

## Setup

Start a fresh `/bin/bash` with Xcode command line tools, native stable Rust, Python 3, ffmpeg and ffprobe on PATH. Use a quiet physical Mac on AC, fixed power mode, adequate free space and trusted binaries. Stop on setup failure. Keep this shell open. Use a clean account without installed encoder policies for defaults.

```bash
set -eo pipefail
for k in $(compgen -e | grep '^EFFECTCRAFT_' || true); do unset "$k"; done
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS CARGO_TARGET_DIR RAYON_NUM_THREADS
export RUSTUP_TOOLCHAIN=stable
D=$(mktemp -d "$HOME/ec-mac.XXXXXXXX")
echo "$D"
cd "$D"
git clone --single-branch --branch 10wh/all --no-tags https://github.com/arnav-hiwarkar/effectcraft.git fork
cd fork
git checkout --detach 625bd4fe46
git merge-base --is-ancestor HEAD origin/10wh/all
[[ $(git rev-parse HEAD) == 625bd4fe46* ]]
{ git rev-parse HEAD; sw_vers; uname -m; sysctl hw.model hw.memsize hw.ncpu machdep.cpu.brand_string
  system_profiler SPDisplaysDataType; pmset -g custom; df -h .
  rustc -Vv; cargo -V; python3 -V; ffmpeg -version; ffprobe -version
} > "$D/host.txt"
build_cli() (
  cd "$D/$1"
  git rev-parse HEAD > "$D/$1.sha"
  cargo build --locked --release -p effectcraft-cli --bin effectcraft-cli --target-dir "$D/t-$1" 2>&1 | tee "$D/$1.build"
  shasum -a 256 "$D/t-$1/release/effectcraft-cli" >> "$D/$1.sha"
)
build_cli fork
F="$D/t-fork/release/effectcraft-cli"
"$F" --help > "$D/help.txt"
```

### Optional stock build

Use the fork tag if available, otherwise fetch only the public release tag read-only. Record the resolved SHA. Stop if unavailable or locked build fails. Never substitute branch tip.

```bash
git fetch --no-tags origin refs/tags/v0.27.1:refs/tags/v0.27.1 ||
  git fetch --no-tags https://github.com/storytold/effectcraft.git refs/tags/v0.27.1:refs/tags/v0.27.1
git worktree add --detach "$D/base" 'v0.27.1^{commit}'
build_cli base
B="$D/t-base/release/effectcraft-cli"
"$B" --help > "$D/base-help.txt"
```

## Runner

Use the **same immutable project and media** readable by both builds, one active comp, full duration, no missing assets. Enter the absolute path without shell quotes. Repeat the input block when changing scenes. Use unique labels per run. Fresh process and output count as process-cold only. Keep OS cache state comparable. Record source hashes and expected frame count separately.

```bash
read -r -p 'Absolute .ecproj path: ' P
test -f "$P"
shasum -a 256 "$P" >> "$D/inputs.txt"
```

```bash
run_movie() (
  label=$1; cli=$2; fmt=$3; shift 3
  mkdir "$D/$label"
  cd "$D/$label"
  args=("$cli" render --project "$P" --format "$fmt" --audio off --out "$PWD/movie.mp4" --json "$@")
  printf '%q ' "${args[@]}" > command.txt
  env | grep '^EFFECTCRAFT_' >> command.txt || true
  vm_stat > vm.before
  /usr/bin/time -l "${args[@]}" > result.json 2> timing.log || { cat timing.log; exit 1; }
  vm_stat > vm.after
  ffprobe -v error -count_frames -show_streams -show_format -of json movie.mp4 > streams.json
  ffprobe -v error -select_streams v:0 -show_packets -show_data_hash sha256 -of compact movie.mp4 > packets.txt
  ffmpeg -v error -xerror -i movie.mp4 -map 0:v:0 -fps_mode passthrough -f framehash -hash sha256 frames.txt
  shasum -a 256 movie.mp4 > digest.txt
  python3 -m json.tool result.json > counters.txt
  grep -Ei 'encoder|hardware|fallback|gop|lane|worker|cache|reuse|gpu|upload|readback|decode|render|mux|drain' counters.txt || true
  cat timing.log
)
rate=(--bitrate 12000)
sw=(--video-encoder software)
```

### Cold baseline only

```bash
run_movie base1 "$B" h264 "${rate[@]}"
run_movie fork1 "$F" h264 "${rate[@]}"
run_movie fork2 "$F" h264 "${rate[@]}"
run_movie base2 "$B" h264 "${rate[@]}"
```

Verify both actually used CPU and software with identical dimensions, FPS, range, colour and rate. For a claim repeat in balanced pairs with fresh labels, retain all failures and report paired wall ratios and uncertainty. Include startup through final close. Keep internal overlapping stage times separate. A demo or two pairs cannot establish 5×.

### GOP budget only

Use ≥300 frames of animated generated UHD without movie layers, then real UHD long-GOP cuts with new labels. HEVC quality allows independent groups. Bitrate debt or a shared movie cursor can serialize. Check the actual pin before trying [#268](findings/restart-gop-budget.md).

```bash
q=(--video-encoder software --rate-control quality --video-quality 70 --keyint 30)
if git grep -n EFFECTCRAFT_GOP_RAM -- crates/export/src; then
  run_movie off "$F" hevc "${q[@]}"
  EFFECTCRAFT_GOP_RAM=1 run_movie ram "$F" hevc "${q[@]}"
  for f in packets.txt frames.txt digest.txt; do cmp "$D/off/$f" "$D/ram/$f"; done
else
  echo 'Budget switch absent. Skip #268.'
fi
```

Record sampled free RAM, actual granted and opened lanes, groups, queue stalls, peak RSS and serial fallback. If absent, attach a separate Instruments Time Profiler trace showing concurrent encoder work or mark unproven. Never infer lane count from RAM. Check ±1 frame at each seam, cancellation and source replacement on disposable copies. Reject any identity mismatch, >0.3 dB boundary loss or <1.3× whole on the two-engine target.

### VideoToolbox only

Build standalone helpers once for encode or native decode. Save the generated lock and binary hashes.

```bash
H="$D/vt/release"
cargo build --release --bins --manifest-path helpers/videotoolbox/Cargo.toml --target-dir "$D/vt" 2>&1 | tee "$D/vt.build"
cp helpers/videotoolbox/Cargo.lock "$D/vt.lock"
V="$H/effectcraft-helper-videotoolbox"
N="$H/effectcraft-decoder-videotoolbox"
shasum -a 256 "$V" "$N" > "$D/vt.sha"
```

**Encode** on moving 1080p SDR 8-bit content, including texture and abrupt cuts. Use only the requested codec if time is limited.

```bash
for c in h264 hevc; do
  run_movie "$c-sw" "$F" "$c" "${rate[@]}" "${sw[@]}"
  run_movie "$c-auto" "$F" "$c" "${rate[@]}" --video-encoder auto
  run_movie "$c-vt" "$F" "$c" "${rate[@]}" --video-encoder hardware --video-helper "vt-probe=$V"
done
if "$F" render --project "$P" --format h264 --audio off --bitrate 12000 \
  --video-encoder hardware --video-helper "vt-probe=$D/missing" --out "$D/refuse.mp4" --json > "$D/refusal.log" 2>&1
then echo 'FAIL forced request succeeded'; exit 1; fi
test ! -e "$D/refuse.mp4"
cat "$D/refusal.log"
```

Confirm refusal reason. Forced must prove live hardware or fail cleanly. Auto may stay software. Save timing.encoder, probe, calibration key or absence, selected profile, rate, samples submitted/drained, bytes and fallback reason. Compare decoded quality against the same lossless reference including first frame and chroma. One bitrate is only a smoke test. Require matched quality/size curves before preferring hardware.

**Decode** on full-resolution supported closed-IDR AVC MP4 footage, alternating distant cuts then sequential control. Keep software output fixed. Choose FFmpeg or native as needed.

```bash
run_movie cpuDec "$F" h264 "${sw[@]}" "${rate[@]}"
FF=$(python3 -c 'import os,shutil; print(os.path.realpath(shutil.which("ffmpeg")))')
EFFECTCRAFT_HW_DECODE=videotoolbox EFFECTCRAFT_HW_FFMPEG="$FF" run_movie vtDec "$F" h264 "${sw[@]}" "${rate[@]}"
EFFECTCRAFT_HW_DECODE=videotoolbox-native EFFECTCRAFT_HW_VT_DECODER="$N" run_movie nativeDec "$F" h264 "${sw[@]}" "${rate[@]}"
EFFECTCRAFT_HW_DECODE=videotoolbox EFFECTCRAFT_HW_FFMPEG="$FF" EFFECTCRAFT_HW_PREFETCH=1 run_movie pool "$F" h264 "${sw[@]}" "${rate[@]}"
```

Compare pool to vtDec. Check actual helper use, returned ordinals, PTS, preroll, launches, window hits, downloads and software fallback. Inspect reordered frames, cuts and seeks against software. Lossy output hashes screen for differences only. Require source-plane evidence for exact decode parity. Downloads count as host copies. Missing device evidence stays unknown.

### GPU only

Use an effects-heavy comp and a dense control. Capture Metal System Trace separately from timed runs if placement is unclear.

```bash
run_movie cpu "$F" h264 "${sw[@]}" "${rate[@]}"
run_movie metal "$F" h264 "${sw[@]}" "${rate[@]}" --gpu
cmp "$D/cpu/frames.txt" "$D/metal/frames.txt" || echo 'Inspect differences against lossless CPU frames'
```

Require a physical Metal adapter. Report GPU/CPU picture operations, unknowns, ROI, uploads/readbacks and bytes, waits and fallback reasons. Full GPU requires all picture work accounted for on device, zero CPU picture work and zero unknowns. Require parity, ≥10% whole saving and ≤2% dense slowdown. Decode and encoder import need independent proof.

### Repeat only

Use a silent edited copy with a visible interior change and identical duration. Share only the test cache across processes. Keep fresh references independent.

```bash
for state in seed edit; do
  if [[ $state == edit ]]; then read -r -p 'Absolute edited .ecproj path: ' P; fi
  for pass in fresh fill repeat; do
    cache="$D/shared"
    if [[ $pass == fresh ]]; then cache="$D/$state-ref"; fi
    run_movie "$state-$pass" "$F" h264 "${sw[@]}" "${rate[@]}" --disk-cache "$cache"
    for f in frames.txt digest.txt; do cmp "$D/$state-fresh/$f" "$D/$state-$pass/$f"; done
  done
done
if cmp -s "$D/seed-fresh/frames.txt" "$D/edit-fresh/frames.txt"; then echo 'INVALID invisible edit'; fi
```

Check hit/miss and rendered/reused counts. Fresh must miss, unchanged repeats should hit all eligible frames, changed pictures must invalidate. A wrong frame fails immediately. Report repeat time separately.

## Paste back only the requested rows

Keep raw directories locally. Redact private paths. Missing counters mean unknown, never zero. macOS time -l reports maximum RSS in bytes for the measured command. Report helper memory separately. Flag swap or thermal pressure. Skip Linux-only host counters.

```text
Mac / chip / RAM / macOS / power / tools / SHA + binary hashes
Scene + input hashes / WxH / fps / frames / expected cuts / codec + settings
Row / flags / run order / cold or repeat / exit / actual backend + fallback
Wall samples / user + sys / peak RSS / swap / render + encode + drain + mux
GOP grants/opened / VT probe + calibration + samples / decode windows + copies
Metal adapter / GPU + CPU + unknown ops / transfer counts + bytes / cache hits + misses
Output bytes / frames + PTS / packets / decoded hashes / quality + seam checks
Control÷trial wall / uncertainty / PASS, FAIL, UNKNOWN or SKIP + reason
First error or mismatch / raw JSON, stderr and trace locations
```

## Update 2026-12-30 ~14:05 IST
Fork head 625bd4fe46 includes #305 Mac counters (21338082a4, test_compare 12/12 Linux simulated Darwin) and #243 strict-HW refusal. Performance/HW claims HOLD until physical Mac paired receipts vs v0.27.1 (5 pairs, pinned SHAs, frame parity, valid counters). Use bench/export-pair/README.md Mac process counters section.
