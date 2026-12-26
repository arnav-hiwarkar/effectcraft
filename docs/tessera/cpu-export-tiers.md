# CPU conversion and release build experiments

**Status at the d63286cb9 integration base.** No production build tier was enabled. These are prospective experiments for a separate build host. No whole-export speedup has been measured for this revision.

## What actually runs

The [release profile](../../Cargo.toml) selects thin LTO and one codegen unit. The [export comparison](../../.github/workflows/export-bench-gate.yml) builds a locked release CLI. The checked-in Linux and macOS packaging scripts specify no PGO or machine-wide CPU upgrade. Windows sets static CRT flags. The [FreeBSD package](../../packaging/freebsd/package.sh) defaults to 16 units and LTO off. Record the effective environment and toolchain on the builder, since external flags can override these defaults. [Linux packaging](../../packaging/linux/package.sh) strips staged executables, so save the linked binary before that step.

[CPU selection](../../crates/raster/src/yuv/dispatch.rs) guards the planar and semiplanar BT.709 difference-average conversion paths. Each full pair of input rows produces two Y rows and one chroma row.

| Running target | Runtime requirement | Work per pair |
|---|---|---|
| x86-64 | Locked pulp V3 token, including AVX2, FMA, BMI1/2 and LZCNT | 16 columns per block. Split reciprocal for exact byte normalization. |
| AArch64 | Locked pulp Neon token | Planar 16-column groups and one optional 8-column group. NV12 and P010 use 8 columns. Byte normalization uses the division table. |
| Other targets or missing token | Portable baseline | Planar and byte surfaces use 16-column portable blocks followed by complete cells. Float surfaces use the existing per-cell writer. |

The [planar code](../../crates/raster/src/yuv.rs) uses fixed scales for 8- and 10-bit storage. An even 26-column patch on Arm has 16 + 8 native columns and a two-column portable tail. Source width bounds the work even when the destination pitch is wider. Edge cells in odd pictures count real samples. Byte surfaces require even dimensions. Float P010 preserves sub-byte RGB steps. VP9 mean-colour sampling has a separate edge rule. Dithered float conversion must retain absolute coordinates.

A feature token authorizes only the corresponding kernel. A whole executable compiled with `-Ctarget-cpu=x86-64-v3` can execute v3 instructions before any Rust dispatch runs. Keep the broadly compatible artifact as default. If a separate v3 build is evaluated, select it externally on hosts verified for the complete [x86-64-v3 level](https://gcc.gnu.org/onlinedocs/gcc/x86-Options.html) and OS vector state. Never infer that level from AVX2 alone or from the pulp token. Do not ship `target-cpu=native`. See [Rust dynamic CPU detection](https://doc.rust-lang.org/std/arch/index.html#dynamic-cpu-feature-detection) and [target CPU options](https://doc.rust-lang.org/rustc/codegen-options/index.html#target-cpu).

## Paired build plan

Use one source revision, lockfile, target, compiler, feature set, linker and thread budget per comparison. Save executable digests and effective flags. Compare portable release against portable PGO first, then each against its own v3 variant on verified x86 hosts. Generate fresh profiles per target and tier. Compare BOLT only against its exact pre-rewrite input. Remeasure the combined candidate directly.

### Instrumentation PGO

The following Linux CLI example follows [rustc's PGO procedure](https://doc.rust-lang.org/rustc/profile-guided-optimization.html). Use a fresh absolute workspace for each trial, with the matching LLVM tools available. Set `TRAIN_SET` to a directory of distinct training projects with a composition named Main. Keep the 20 timed projects out of that directory. This command sequence illustrates one output format. Include separate training jobs for codecs and depths being evaluated. Require successful renders and nonempty profiles before profile use.

```sh
set -eu
target=x86_64-unknown-linux-gnu
trial=$(mktemp -d "$HOME/export-profile.XXXXXXXX")
mkdir "$trial/raw" "$trial/output"
flags=""
# On a separately qualified x86-64-v3 host, repeat in a fresh directory
# with flags="-Ctarget-cpu=x86-64-v3" for every build in that comparison.
export CARGO_TARGET_DIR="$trial/artifacts"
RUSTFLAGS="$flags" cargo build --locked --release --target "$target" -p effectcraft-cli
cli="$CARGO_TARGET_DIR/$target/release/effectcraft-cli"
cp "$cli" "$trial/baseline"
RUSTFLAGS="$flags -Cprofile-generate=$trial/raw" cargo build --locked --release --target "$target" -p effectcraft-cli
for project in "$TRAIN_SET"/*.ecproj
do
    name=$(basename "$project" .ecproj)
    "$cli" render "$project" --comp Main --format h264 --out "$trial/output/$name.mp4" --json
done
llvm-profdata merge -o "$trial/merged.profdata" "$trial/raw"
RUSTFLAGS="$flags -Cprofile-use=$trial/merged.profdata" cargo build --locked --release --target "$target" -p effectcraft-cli
cp "$cli" "$trial/pgo"
```

An explicit target keeps target instrumentation out of host build scripts. Use an actual AArch64 builder and target for the NEON cohort. Preserve required platform flags in every arm. A CLI profile cannot establish GUI, helper or driver gains. Never time the instrumented executable as the candidate.

### Post-link layout with BOLT

Limit this experiment to supported x86-64 or AArch64 ELF binaries on Linux. Retain the symbol table and request relocations with `-Clink-arg=-Wl,--emit-relocs` when using a compiler-driver linker. Apply the same link settings to the comparison control. Collect a fresh profile after PGO or any relink. For an eligible host with user-space branch sampling, the [LLVM BOLT guide](https://github.com/llvm/llvm-project/blob/main/bolt/README.md) describes this sequence for a representative training run.

```sh
perf record -e cycles:u -j any,u -o "$trial/perf.data" -- "$linked" render "$project" --comp Main --format h264 --out "$trial/layout.mp4"
perf2bolt -p "$trial/perf.data" -o "$trial/export.fdata" "$linked"
llvm-bolt "$linked" -data="$trial/export.fdata" -o "$trial/layout-cli" -reorder-blocks=ext-tsp -reorder-functions=cdsort
```

Here `linked` names the exact unstripped control with relocations. Lack of branch sampling, incompatible relocations, missing symbols or stale profiles leave this arm unmeasured. Do not apply this recipe to Mach-O or PE. Strip and package both variants identically after rewriting. Repeat output, crash reporting and unwind validation on the staged binaries.

## Falsification and decision

1. On real AArch64 and x86-64 hosts, compare the production writers with the [independent scalar oracle](../../crates/raster/src/yuv/tests.rs). Cover the 8- and 16-column transitions, offset inputs, odd strides, repeated blocks, half-code chroma, absolute dither positions and odd last cells. Include a portable host without V3. Record the selected feature token and inspect the optimized hot loop for packed arithmetic. A passing parity comparison alone does not prove vector instructions ran.
2. Use the [fork census protocol](../../bench/ci_gate.py) with both arms built from the same SHA. Stage distinct binary digests with real build records. The default workflow builds ordinary release binaries and does not automatically measure these flags. Keep the generator and verifier pins, five alternating fresh-process pairs, disk cache off, matching encoder configuration and a fixed worker count. Separate CPU conversion from GPU, helper, replay and warm-cache results.
3. Report demo, title, cards, moving, footage and audio, heavy effects, 4K, alpha, deep 10-bit and odd geometry, including all extra scenes. Report geometric mean and worst wall and peak RSS ratios including holds. Record exact output verification, frame count, colour codes, audio and timestamps. Missing results, output differences or a regression hold block promotion.
4. For each build tier, reject a geometric mean wall-time reduction below 5% against its matched control. With base/head ratios this requires at least 1/0.95, about 1.053×. Retest borderline results independently. The conversion hypothesis also fails on a repeatable dense-frame slowdown. A 10× whole-export claim needs measured end-to-end pairs. Even an infinitely fast converter cannot achieve it when conversion occupies under 90% of the starting wall time.
