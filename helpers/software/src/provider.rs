use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::unix::fs::MetadataExt;

use crate::{HevcParallelism, Install, Provider, Request, invalid};

pub(super) fn pinned(provider: Provider, install: &Install<'_>, sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>) -> io::Result<File> {
    pinned_program(provider.executable_name(), install, sha256)
}

impl Provider {
    /// Fixed basename shared by managed discovery and descriptor verification.
    pub fn executable_name(self) -> &'static str {
        match self {
            Provider::FfmpegAomRealtime8 | Provider::FfmpegX265Nv12 | Provider::FfmpegX265P010 => "ffmpeg",
            Provider::SvtAv1Offline(_)
            | Provider::SvtAv1Tier { .. }
            | Provider::SvtAv1P10
            | Provider::SvtAv1P10Screen
            | Provider::SvtAv1P10Grain8
            | Provider::SvtAv1SceneGrain(_) => "SvtAv1EncApp",
            Provider::AomAv1Realtime8
            | Provider::AomAv1LumaGrain
            | Provider::AomAv1Realtime10
            | Provider::AomAv1Good6
            | Provider::AomAv1Realtime8Screen
            | Provider::AomAv1Realtime10Screen
            | Provider::AomAv1Good6Screen
            | Provider::AomAv1Superres(_) => "aomenc",
            Provider::KvazaarHevcFast
            | Provider::KvazaarHevcScreen
            | Provider::KvazaarHevcIntra
            | Provider::KvazaarHevcFixed(_)
            | Provider::KvazaarHevcB8
            | Provider::KvazaarHevcWpp
            | Provider::KvazaarHevcTiles => "kvazaar",
        }
    }
}

pub(super) fn pinned_program(name: &str, install: &Install<'_>, sha256: impl FnOnce(&mut File) -> io::Result<[u8; 32]>) -> io::Result<File> {
    let path = install.executable;
    if !path.is_absolute() || path.file_name() != Some(OsStr::new(name)) {
        return Err(invalid("expected the absolute path of the selected encoder"));
    }
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.mode() & 0o6022 != 0 || meta.mode() & 0o111 == 0 {
        return Err(invalid("expected a regular executable without set-id or group/world write"));
    }
    // Require an immutable trusted installation. Execute this descriptor, never
    // resolve the name again after fingerprinting it.
    let mut file = File::open(path)?;
    let identity = |m: &std::fs::Metadata| (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
    if identity(&meta) != identity(&file.metadata()?) {
        return Err(invalid("encoder changed while opening"));
    }
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
    if &magic != b"\x7fELF" {
        return Err(invalid("expected a native ELF encoder"));
    }
    file.rewind()?;
    if sha256(&mut file)? != install.expected_sha256 || identity(&meta) != identity(&file.metadata()?) {
        return Err(invalid("encoder pin mismatch or executable changed during hashing"));
    }
    Ok(file)
}

// Both libaom front ends take log2(columns). Keep the width limits,
// but don't split prediction across more columns than we have workers.
fn aom_tile_columns_log2(width: u32, threads: u32) -> u32 {
    u32::from(width >= 1280 && threads >= 2) + u32::from(width >= 2560 && threads >= 4)
}

impl Request {
    /// Use the same conservative hint for SVT1 and the CLI. Modern SVT
    /// interprets --lp as a parallelism level, older builds as a CPU count.
    /// Neither interpretation guarantees a hard worker limit.
    pub fn svt_parallelism_level(self) -> u32 {
        let level = if self.threads >= 8 && self.width >= 1920 { 2 } else { 1 };
        level.min(self.svt_ram_limit())
    }

    pub(super) fn argv(self) -> Vec<String> {
        let Self { provider, width, height, fps_num, fps_den, frames, target_kbps, keyint, threads } = self;
        let fps = format!("{fps_num}/{fps_den}");
        let mut args = Vec::new();
        let mut pairs = |items: &[(&str, &str)]| {
            for &(flag, value) in items {
                args.push(flag.to_owned());
                args.push(value.to_owned());
            }
        };
        match provider {
            Provider::FfmpegAomRealtime8 | Provider::FfmpegX265Nv12 | Provider::FfmpegX265P010 => {
                // No filename, shell, probing of other streams or guessed timebase.
                // Close stdin at the exact picture count. A frame cap could exit
                // early and hide a broken producer or truncate the drain.
                let rate = (target_kbps * 1000).to_string();
                let (input, output) = match provider.surface_depth() {
                    Some(10) => ("p010le", "yuv420p10le"),
                    Some(_) => ("nv12", "yuv420p"),
                    None => ("yuv420p", "yuv420p"),
                };
                pairs(&[
                    ("-v", "error"),
                    ("-f", "rawvideo"),
                    ("-pixel_format", input),
                    ("-video_size", &format!("{width}x{height}")),
                    ("-framerate", &fps),
                    ("-threads", "1"),
                    // A raw 120 fps stream can otherwise exhaust WINDOW
                    // before the demuxer ends its initial stream analysis.
                    // Every input property is already fixed above.
                    ("-probesize", "32"),
                    ("-analyzeduration", "1"),
                    ("-fpsprobesize", "0"),
                    ("-filter_threads", "1"),
                    // Output-only tagging lets swscale reinterpret already
                    // limited BT.709 samples as an unknown input matrix.
                    ("-color_primaries", "bt709"),
                    ("-color_trc", "bt709"),
                    ("-colorspace", "bt709"),
                    ("-color_range", "tv"),
                    ("-i", "pipe:0"),
                    ("-map", "0:v:0"),
                    ("-fps_mode", "passthrough"),
                    ("-threads", &threads.to_string()),
                    ("-b:v", &rate),
                    ("-g", &keyint.to_string()),
                    ("-color_primaries", "bt709"),
                    ("-color_trc", "bt709"),
                    ("-colorspace", "bt709"),
                    ("-color_range", "tv"),
                ]);
                if provider.is_hevc() {
                    // One frame worker, no lookahead or frame reordering. Reserve
                    // the remaining requested workers for wavefront processing.
                    let pool = if threads == 1 { "none".into() } else { (threads - 1).to_string() };
                    let options = format!(
                        "aud=1:repeat-headers=1:open-gop=0:bframes=0:rc-lookahead=0:scenecut=0:info=0:high-tier=0:pools={pool}:frame-threads=1:colorprim=bt709:transfer=bt709:colormatrix=bt709:range=limited"
                    );
                    pairs(&[("-c:v", "libx265"), ("-pix_fmt", output), ("-preset", "ultrafast"), ("-tune", "zerolatency"), ("-x265-params", &options)]);
                } else {
                    pairs(&[
                        ("-c:v", "libaom-av1"),
                        ("-usage", "realtime"),
                        ("-cpu-used", "8"),
                        ("-lag-in-frames", "0"),
                        ("-row-mt", "1"),
                        ("-tile-columns", &aom_tile_columns_log2(width, threads).to_string()),
                        ("-minrate", &rate),
                        ("-maxrate", &rate),
                        ("-bufsize", &rate),
                        // Some wrappers otherwise leave primaries and transfer unspecified.
                        ("-aom-params", "color-primaries=bt709:transfer-characteristics=bt709:matrix-coefficients=bt709"),
                    ]);
                }
                pairs(&[("-flush_packets", "1"), ("-f", if provider.is_hevc() { "hevc" } else { "ivf" })]);
                // Otherwise a truncated final raw picture can exit successfully.
                args.insert(0, "-xerror".into());
                args.insert(0, "-nostdin".into());
                args.push("pipe:1".into());
            }
            Provider::SvtAv1Offline(_) | Provider::SvtAv1Tier { .. } => {
                let Some((preset, crf)) = self.offline_svt() else { return args };
                let color = if let Provider::SvtAv1Tier { color, .. } = provider {
                    pairs(&[("--tune", "0")]);
                    color
                } else {
                    crate::SvtColor::Rec709
                };
                let [primaries, transfer, matrix] = color.codes();
                pairs(&[
                    ("-i", "stdin"),
                    ("-b", "/dev/stdout"),
                    ("--progress", "0"),
                    ("-w", &width.to_string()),
                    ("-h", &height.to_string()),
                    ("-n", &frames.to_string()),
                    ("--fps-num", &fps_num.to_string()),
                    ("--fps-denom", &fps_den.to_string()),
                    ("--input-depth", if color == crate::SvtColor::Rec709 { "8" } else { "10" }),
                    ("--lp", &self.svt_parallelism_level().to_string()),
                    ("--preset", &preset.to_string()),
                    ("--pred-struct", "2"),
                    ("--hierarchical-levels", "3"),
                    ("--lookahead", "0"),
                    ("--enable-overlays", "0"),
                    ("--rc", "0"),
                    ("--crf", &crf.to_string()),
                    ("--keyint", &keyint.to_string()),
                    ("--irefresh-type", "2"),
                    ("--color-primaries", primaries),
                    ("--transfer-characteristics", transfer),
                    ("--matrix-coefficients", matrix),
                    ("--color-range", "0"),
                ]);
            }
            Provider::SvtAv1P10 | Provider::SvtAv1P10Screen | Provider::SvtAv1P10Grain8 | Provider::SvtAv1SceneGrain(_) => pairs(&[
                ("-i", "stdin"),
                ("-b", "/dev/stdout"),
                ("--progress", "0"),
                ("-w", &width.to_string()),
                ("-h", &height.to_string()),
                ("-n", &frames.to_string()),
                ("--fps-num", &fps_num.to_string()),
                ("--fps-denom", &fps_den.to_string()),
                ("--input-depth", "8"),
                ("--lp", &self.svt_parallelism_level().to_string()),
                ("--preset", "10"),
                ("--pred-struct", "1"),
                ("--lookahead", "0"),
                ("--rc", "2"),
                ("--tbr", &target_kbps.to_string()),
                // Closed groups, and no filtered or overlaid reference pictures.
                ("--keyint", &keyint.to_string()),
                ("--irefresh-type", "2"),
                ("--enable-tf", "0"),
                ("--enable-overlays", "0"),
                ("--color-primaries", "1"),
                ("--transfer-characteristics", "1"),
                ("--matrix-coefficients", "1"),
                ("--color-range", "0"),
            ]),
            Provider::AomAv1Realtime8
            | Provider::AomAv1LumaGrain
            | Provider::AomAv1Realtime10
            | Provider::AomAv1Good6
            | Provider::AomAv1Realtime8Screen
            | Provider::AomAv1Realtime10Screen
            | Provider::AomAv1Good6Screen
            | Provider::AomAv1Superres(_) => {
                let good = matches!(provider, Provider::AomAv1Good6 | Provider::AomAv1Good6Screen | Provider::AomAv1Superres(_));
                let screen = matches!(provider, Provider::AomAv1Realtime8Screen | Provider::AomAv1Realtime10Screen | Provider::AomAv1Good6Screen);
                args.extend(
                    [
                        "--codec=av1",
                        "--ivf",
                        "--i420",
                        "--bit-depth=8",
                        "--input-bit-depth=8",
                        "--passes=1",
                        if good { "--good" } else { "--rt" },
                        match provider {
                            Provider::AomAv1Good6 | Provider::AomAv1Good6Screen | Provider::AomAv1Superres(_) => "--cpu-used=6",
                            Provider::AomAv1Realtime10 | Provider::AomAv1Realtime10Screen => "--cpu-used=10",
                            _ => "--cpu-used=8",
                        },
                        "--lag-in-frames=0",
                        "--end-usage=cbr",
                        "--color-primaries=bt709",
                        "--transfer-characteristics=bt709",
                        "--matrix-coefficients=bt709",
                        "--row-mt=1",
                    ]
                    .map(String::from),
                );
                if screen {
                    // These switches permit the tools. Speed features and
                    // block decisions still determine whether they are used.
                    args.extend(["--tune-content=screen", "--enable-palette=1", "--enable-intrabc=1"].map(String::from));
                }
                if let Provider::AomAv1Superres(denom) = provider {
                    args.extend(["--superres-mode=1".into(), format!("--superres-denominator={denom}"), format!("--superres-kf-denominator={denom}")]);
                }
                args.extend([
                    format!("--width={width}"),
                    format!("--height={height}"),
                    format!("--fps={fps}"),
                    format!("--timebase={fps_den}/{fps_num}"),
                    format!("--target-bitrate={target_kbps}"),
                    "--kf-min-dist=0".into(),
                    format!("--kf-max-dist={keyint}"),
                    format!("--threads={threads}"),
                    format!("--tile-columns={}", aom_tile_columns_log2(width, threads)),
                    "-o".into(),
                    "-".into(),
                    "-".into(),
                ]);
            }
            Provider::KvazaarHevcFast
            | Provider::KvazaarHevcScreen
            | Provider::KvazaarHevcIntra
            | Provider::KvazaarHevcFixed(_)
            | Provider::KvazaarHevcB8
            | Provider::KvazaarHevcWpp
            | Provider::KvazaarHevcTiles => {
                let intra = provider == Provider::KvazaarHevcIntra || provider.fixed_qp().is_some();
                // Only independent pictures may overlap in this recipe. Keep
                // the same window for the trial and the actual movie.
                let overlap = provider == Provider::KvazaarHevcIntra && threads > 1 && frames > 1;
                let layout = self.hevc_parallelism();
                let workers = layout.map_or_else(|| self.wavefront_workers(overlap), HevcParallelism::workers);
                pairs(&[
                    ("--input", "-"),
                    ("--output", "-"),
                    ("--input-res", &format!("{width}x{height}")),
                    ("--input-fps", &fps),
                    ("--input-bitdepth", "8"),
                    ("--preset", if intra { "ultrafast" } else { "fast" }),
                    ("--threads", &workers.to_string()),
                    ("--gop", if provider == Provider::KvazaarHevcB8 { "8" } else { "0" }),
                    ("--owf", if overlap { "1" } else { "0" }),
                    ("--bitrate", &(target_kbps * 1000).to_string()),
                    ("--period", &self.period().to_string()),
                    // Every key picture must be a start for decoding: repeat the parameter sets.
                    ("--vps-period", "1"),
                    ("--colorprim", "bt709"),
                    ("--transfer", "bt709"),
                    ("--colormatrix", "bt709"),
                    ("--range", "tv"),
                ]);
                // Measure quality from independent decodes. Omit encoder
                // identification from both sides of payload comparisons.
                args.extend(["--no-open-gop", "--aud", "--no-psnr", "--no-info"].map(String::from));
                if provider == Provider::KvazaarHevcScreen {
                    // Override the preset last. Integer scrolling needs no
                    // fractional search. Offer transform skip for sharp edges.
                    args.extend(["--transform-skip", "--subme", "0", "--ref", "1"].map(String::from));
                }
                if let Some(qp) = provider.fixed_qp() {
                    // The preset must not apply a GOP-dependent offset to I pictures.
                    args.extend(["--qp".into(), qp.to_string(), "--intra-qp-offset".into(), "0".into()]);
                }
                if let Some(layout) = layout {
                    match layout {
                        HevcParallelism::Wavefront { .. } => args.push("--wpp".into()),
                        HevcParallelism::Tiles { columns, rows } => {
                            args.extend(["--tiles".into(), format!("{columns}x{rows}"), "--no-wpp".into()]);
                        }
                    }
                }
            }
        }
        if provider == Provider::SvtAv1P10Screen {
            // The installed preset still decides which tools and partitions to try.
            args.extend(["--scm", "1"].map(String::from));
        }
        let strength = match provider {
            Provider::SvtAv1P10Grain8 => Some(8),
            Provider::SvtAv1SceneGrain(noise) => Some(noise.strength()),
            _ => None,
        };
        if let Some(level) = strength {
            // Defaults differ across SVT releases. Always remove estimated
            // noise before coding to avoid layering grain over coded noise.
            args.extend(["--film-grain".into(), level.to_string(), "--film-grain-denoise".into(), "1".into()]);
        }
        args
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(provider: Provider, width: u32, height: u32, threads: u32) -> Request {
        Request { provider, width, height, fps_num: 30000, fps_den: 1001, frames: 120, target_kbps: 4000, keyint: 60, threads }
    }

    #[test]
    fn film_grain_uses_one_denoise_pass_and_preserves_cbr_and_keyint() {
        let mut seed = 329u32;
        let chart: Vec<_> = (0..128 * 96)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                88 + (seed >> 28) as u8
            })
            .collect();
        let noise = crate::SceneNoise::estimate(128, 96, &chart).unwrap();
        for (provider, level) in
            [(Provider::SvtAv1P10, None), (Provider::SvtAv1P10Grain8, Some(8)), (Provider::SvtAv1SceneGrain(noise), Some(noise.strength()))]
        {
            let movie = Request { frames: 3, keyint: 2, target_kbps: 1200, ..request(provider, 128, 96, 2) };
            let args = movie.argv();
            let values = |name: &str| args.windows(2).filter(|pair| pair[0] == name).map(|pair| pair[1].as_str()).collect::<Vec<_>>();
            assert_eq!(values("--rc"), ["2"]);
            assert_eq!(values("--tbr"), [movie.target_kbps.to_string()]);
            assert_eq!(values("--keyint"), [movie.keyint.to_string()]);
            if let Some(strength) = level {
                assert_eq!(values("--film-grain"), [strength.to_string()]);
                assert_eq!(values("--film-grain-denoise"), ["1"]);
            } else {
                assert!(values("--film-grain").is_empty() && values("--film-grain-denoise").is_empty());
            }
        }
    }

    #[test]
    fn both_aom_front_ends_budget_columns_in_workers_not_log_units() {
        for threads in [1, 2, 3, 4, 8] {
            let movie = request(Provider::AomAv1Realtime8, 3840, 2160, threads);
            let args = movie.argv();
            let log = args.iter().find_map(|s| s.strip_prefix("--tile-columns=")).unwrap();
            let columns = 1u32 << log.parse::<u32>().unwrap();
            assert!(columns <= threads);
            if threads > 1 {
                assert!(columns > 1);
            }
            let wrapped = Request { provider: Provider::FfmpegAomRealtime8, ..movie }.argv();
            assert!(wrapped.windows(2).any(|pair| pair[0] == "-tile-columns" && pair[1] == log));
        }
    }

    #[test]
    fn kvazaar_anchor_and_reordered_jobs_honour_the_same_worker_budget_as_screen() {
        for provider in [Provider::KvazaarHevcFast, Provider::KvazaarHevcB8, Provider::KvazaarHevcScreen] {
            for threads in [1, 3, 8] {
                let movie = request(provider, 3840, 2160, threads);
                let args = movie.argv();
                let workers: Vec<_> = args.windows(2).filter(|pair| pair[0] == "--threads").map(|pair| pair[1].parse::<u32>().unwrap()).collect();
                assert_eq!(workers, [threads]);
                assert!(args.windows(2).any(|pair| pair[0] == "--bitrate" && pair[1] == (movie.target_kbps * 1000).to_string()));
            }
        }
    }

    #[test]
    fn svt_trials_and_movies_share_a_bounded_explicit_parallelism_hint() {
        let level = |movie: Request| {
            let args = movie.argv();
            let values: Vec<_> = args.windows(2).filter(|pair| pair[0] == "--lp").map(|pair| pair[1].parse::<u32>().unwrap()).collect();
            assert_eq!(values.len(), 1);
            values[0]
        };
        for provider in [Provider::SvtAv1Offline(19), Provider::SvtAv1P10, Provider::SvtAv1P10Screen, Provider::SvtAv1P10Grain8] {
            let mut movie = request(provider, 1920, 1080, 1);
            if matches!(provider, Provider::SvtAv1Offline(_)) {
                movie.target_kbps = 0;
            }
            let minimum = level(movie);
            assert!(minimum > 0 && minimum <= movie.threads);
            for threads in [2, 4, 7, 8, 16, 64] {
                let whole = Request { threads, ..movie };
                let hint = level(whole);
                assert_eq!(level(Request { frames: 1, ..whole }), hint);
                assert_eq!(level(Request { width: 1280, ..whole }), minimum);
                assert!((minimum..=6).contains(&hint));
                assert_eq!(hint > minimum, threads >= 8);
            }
        }
    }

    #[test]
    fn screen_search_keeps_the_plain_rate_colour_and_prediction_recipe() {
        let plain = request(Provider::SvtAv1P10, 3840, 2160, 8);
        let screen = Request { provider: Provider::SvtAv1P10Screen, ..plain };
        let mut expected = plain.argv();
        assert!(!expected.iter().any(|arg| arg == "--scm"));
        expected.extend(["--scm", "1"].map(String::from));
        assert_eq!(screen.argv(), expected);
    }

    #[test]
    fn screen_tuning_preserves_the_entire_speed_matched_recipe() {
        for (base, screen) in [
            (Provider::AomAv1Realtime8, Provider::AomAv1Realtime8Screen),
            (Provider::AomAv1Realtime10, Provider::AomAv1Realtime10Screen),
            (Provider::AomAv1Good6, Provider::AomAv1Good6Screen),
        ] {
            for (width, height) in [(640, 360), (1920, 1080), (3840, 2160)] {
                let movie = request(base, width, height, 4);
                let mut args = Request { provider: screen, ..movie }.argv();
                for flag in ["--tune-content=screen", "--enable-palette=1", "--enable-intrabc=1"] {
                    let index = args.iter().position(|arg| arg == flag).unwrap();
                    assert!(index < args.iter().position(|arg| arg == "-o").unwrap());
                    args.remove(index);
                }
                assert_eq!(args, movie.argv());
            }
        }
    }

    #[test]
    fn fixed_scale_keeps_both_odd_chroma_edges_in_the_input_budget() {
        use crate::{InputPicture, ring::Slots};

        let r = request(Provider::AomAv1Superres(16), 641, 359, 2);
        r.validate().unwrap();
        let chroma = 321 * 180;
        let budget = 2 * (641 * 359 + 2 * chroma);
        assert!(Slots::reusable(r, budget - 1).is_err());
        let mut slots = Slots::reusable(r, budget).unwrap();
        let mut frame = slots.free.pop_front().unwrap();
        assert_eq!((frame.y.len(), frame.u.len(), frame.v.len()), (641 * 359, chroma, chroma));
        frame.view().unwrap().validate(r, 0).unwrap();
        frame.v.pop();
        assert!(frame.view().unwrap().validate(r, 0).is_err());

        for provider in [Provider::AomAv1Good6, Provider::AomAv1Superres(8), Provider::AomAv1Superres(17)] {
            assert!(Request { provider, ..r }.validate().is_err());
        }
    }

    #[test]
    fn parallel_recipes_decline_jobs_without_two_independent_workers() {
        for provider in [Provider::KvazaarHevcWpp, Provider::KvazaarHevcTiles] {
            for (w, h, workers) in [(3840, 2160, 1), (128, 1080, 8), (1920, 64, 8), (1919, 1080, 8), (1920, 1079, 8)] {
                let invalid = request(provider, w, h, workers);
                assert!(invalid.validate().is_err());
                assert!(invalid.hevc_parallelism().is_none());
            }
        }
        assert!(request(Provider::KvazaarHevcFast, 128, 64, 1).validate().is_ok());
    }

    #[test]
    fn kvazaar_worker_pool_counts_partial_ctus_and_only_real_frame_overlap() {
        let workers = |r: Request| {
            r.validate().unwrap();
            let args = r.argv();
            let mut limits = args.windows(2).filter(|pair| pair[0] == "--threads");
            let count = limits.next().unwrap()[1].parse::<u32>().unwrap();
            assert!(limits.next().is_none());
            count
        };
        for provider in [Provider::KvazaarHevcFast, Provider::KvazaarHevcScreen, Provider::KvazaarHevcB8, Provider::KvazaarHevcWpp] {
            for threads in [2, 3, 16] {
                for width in [256, 258, 320, 384, 386] {
                    let r = request(provider, width, 514, threads);
                    let columns = width.div_ceil(64);
                    // CTUs 0, 2, 4, ... in the first row can coincide with
                    // the start of a new row when enough workers are available.
                    assert_eq!(workers(r), (0..columns).step_by(2).count().min(threads as usize) as u32);
                }
            }
        }
        let intra = Request { keyint: 1, ..request(Provider::KvazaarHevcIntra, 1026, 64, 16) };
        let single = Request { frames: 1, ..intra };
        assert_eq!(workers(single), 1);
        assert_eq!(workers(intra), 2 * workers(single));
        assert_eq!(workers(Request { threads: 1, ..intra }), 1);
        // A non-power-of-two budget must round down to a complete grid.
        let wide = request(Provider::KvazaarHevcTiles, 2048, 512, 7);
        assert_eq!(workers(wide), 4);
        assert_eq!(workers(Request { threads: 3, ..wide }), 2);
    }

    #[test]
    fn partial_ctus_and_worker_limits_bound_the_same_layout_in_trial_and_movie() {
        for provider in [Provider::KvazaarHevcWpp, Provider::KvazaarHevcTiles] {
            for (width, height) in [(1026, 514), (1920, 1080), (3840, 2160)] {
                for threads in [2, 3, 4, 7, 8, 16, 64] {
                    let movie = request(provider, width, height, threads);
                    movie.validate().unwrap();
                    let layout = movie.hevc_parallelism().unwrap();
                    let trial = Request { frames: 2, keyint: 8, ..movie };
                    assert_eq!(trial.hevc_parallelism(), Some(layout));
                    assert!((2..=threads).contains(&layout.workers()));
                    let args = movie.argv();
                    let has = |flag: &str| args.iter().any(|s| s == flag);
                    assert!(args.windows(2).any(|a| a[0] == "--threads" && a[1] == layout.workers().to_string()));
                    match layout {
                        HevcParallelism::Wavefront { workers } => {
                            assert!(has("--wpp") && !has("--tiles") && !has("--no-wpp"));
                            assert!((workers - 1) * 128 < width && (workers - 1) * 64 < height);
                        }
                        HevcParallelism::Tiles { columns, rows } => {
                            assert!(has("--no-wpp") && !has("--wpp"));
                            assert!(args.windows(2).any(|a| a[0] == "--tiles" && a[1] == format!("{columns}x{rows}")));
                        }
                    }
                }
            }
        }
    }
}
