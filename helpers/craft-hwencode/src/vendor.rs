//! Candidate configurations for a throwaway probe. The named helper modules
//! own all vendor FFI. No driver was queried to construct these tables.
use serde::{Deserialize, Serialize};

use crate::{AdapterKey, Backend, Chroma, Codec, CodecCaps, Colour, DeviceCaps, Plan, Profile, QualityIntent, Range, RateIntent, RateMode, Refusal};

/// Bare names are identifiers for a restricted system-library resolver.
/// Never search the working directory or PATH. Render nodes are device files.
#[derive(Clone, Copy, Debug)]
pub struct BackendDescriptor {
    pub backend: Backend,
    pub display_name: &'static str,
    pub platforms: &'static [&'static str],
    pub library_candidates: &'static [&'static str],
    pub unsafe_module: &'static str,
    pub licence_note: &'static str,
}

pub fn descriptor(backend: Backend) -> BackendDescriptor {
    let mut d = BackendDescriptor {
        backend,
        display_name: "",
        platforms: &[],
        library_candidates: &[],
        unsafe_module: "",
        licence_note: "Hand-written ABI, runtime system library only. No SDK headers redistributed.",
    };
    match backend {
        Backend::Vt => {
            d.display_name = "VideoToolbox";
            d.platforms = &["macos"];
            d.library_candidates = &[
                "/System/Library/Frameworks/VideoToolbox.framework/VideoToolbox",
                "/System/Library/Frameworks/CoreMedia.framework/CoreMedia",
                "/System/Library/Frameworks/CoreVideo.framework/CoreVideo",
            ];
            d.unsafe_module = "ffi_videotoolbox";
        }
        Backend::Nvenc => {
            d.display_name = "NVENC";
            d.platforms = &["windows", "linux"];
            d.library_candidates = &["nvEncodeAPI64.dll", "libnvidia-encode.so.1"];
            d.unsafe_module = "ffi_nvenc";
        }
        Backend::Amf => {
            d.display_name = "AMF";
            d.platforms = &["windows", "linux"];
            d.library_candidates = &["amfrt64.dll", "libamfrt64.so.1"];
            d.unsafe_module = "ffi_amf";
        }
        Backend::Qsv => {
            d.display_name = "Quick Sync (oneVPL)";
            d.platforms = &["windows", "linux"];
            d.library_candidates = &["libvpl.dll", "libvpl.so.2"];
            d.unsafe_module = "ffi_onevpl";
        }
        Backend::Vaapi => {
            d.display_name = "VA-API";
            d.platforms = &["linux"];
            // Enumerate /dev/dri/renderD* and match the PCI vendor to the
            // render GPU; first-node-found picks the wrong GPU on
            // multi-GPU boxes.
            d.library_candidates = &["libva.so.2", "libva-drm.so.2", "/dev/dri/renderD* (enumerate, match PCI vendor)"];
            d.unsafe_module = "ffi_vaapi";
        }
        Backend::Mock => {
            d.display_name = "Mock (synthetic)";
            d.platforms = &["all"];
            d.unsafe_module = "none";
            d.licence_note = "Synthetic Rust encoder only.";
        }
    }
    d
}

/// During negotiation this is the expected configuration. Only an encoder
/// echo can establish which settings were applied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActualSettings {
    pub backend: Backend,
    pub mode_label: String,
    pub approximate: bool,
    pub settings: Vec<(String, String)>,
    pub notes: Vec<String>,
}

impl ActualSettings {
    fn mode(&mut self, label: &str) {
        self.mode_label = label.to_owned();
    }

    fn set(&mut self, name: &str, value: impl ToString) {
        self.settings.push((name.to_owned(), value.to_string()));
    }

    fn note(&mut self, text: &str) {
        self.notes.push(text.to_owned());
    }
}

// These exclusions apply even if a driver overstates its capabilities.
// Passing them only makes a plan a candidate on suitable generations.
fn screen(backend: Backend, p: &Plan) -> Result<(), Refusal> {
    use Backend::*;
    use Refusal::*;
    if backend == Mock {
        // Synthetic: exercise every plan shape, including alpha and 4:4:4.
        return if p.rate_control.fits(u32::MAX) { Ok(()) } else { Err(RateValueUnsupported) };
    }
    let prores = backend == Vt && p.codec == Codec::ProRes;
    if p.alpha && !(backend == Vt && p.codec == Codec::Hevc || prores && matches!(p.profile, Profile::ProRes4444 | Profile::ProRes4444Xq)) {
        return Err(AlphaUnsupported);
    }
    if (p.chroma == Chroma::Yuv444 && backend != Nvenc && !prores) || (p.chroma == Chroma::Yuv422 && !matches!(backend, Vt | Nvenc | Qsv)) {
        return Err(ChromaUnsupported);
    }
    // 10-bit AVC requires a recent generation (Blackwell on NVENC).
    if p.depth == 10 && p.codec == Codec::H264 && backend != Nvenc {
        return Err(BitDepthUnsupported);
    }
    if (p.codec == Codec::Av1 && backend == Vt) || (p.codec == Codec::Vp9 && !matches!(backend, Qsv | Vaapi)) || (p.codec == Codec::ProRes && !prores) {
        return Err(CodecUnsupported);
    }
    if p.quality == QualityIntent::Archive && matches!(p.rate_control, RateIntent::ConstantQuality{level} if level >= 0.999) && backend != Nvenc && !prores {
        return Err(RateModeUnsupported);
    }
    if !p.rate_control.fits(u32::MAX) {
        return Err(RateValueUnsupported);
    }
    Ok(())
}

/// Translate normalized intent without querying hardware. The helper must
/// still check the exact plan and read back the configuration.
pub fn map_rate(backend: Backend, plan: &Plan) -> Result<ActualSettings, Refusal> {
    screen(backend, plan)?;
    let mut a = ActualSettings { backend, mode_label: String::new(), approximate: false, settings: vec![], notes: vec![] };
    match backend {
        Backend::Vt => videotoolbox(&mut a, plan),
        Backend::Nvenc => nvenc(&mut a, plan),
        Backend::Qsv => onevpl(&mut a, plan),
        Backend::Amf => amf(&mut a, plan)?,
        Backend::Vaapi => vaapi(&mut a, plan),
        Backend::Mock => {
            a.mode(&format!("{:?}", plan.rate_control.mode()));
            a.set("intent", format!("{:?}", plan.rate_control));
            a.set("quality", format!("{:?}", plan.quality));
        }
    }
    Ok(a)
}

fn bps(kbps: u32) -> u64 {
    u64::from(kbps) * 1000
}

fn videotoolbox(a: &mut ActualSettings, p: &Plan) {
    use RateIntent::*;
    // DataRateLimits is a byte budget and a window in seconds.
    let limit = |peak| format!("[{},1]", bps(peak) / 8);
    match p.rate_control {
        BitratePeak { kbps, peak_kbps } => {
            a.mode("AverageBitRate + DataRateLimits");
            a.set("AverageBitRate", bps(kbps));
            a.set("DataRateLimits", limit(peak_kbps));
        }
        Cbr { kbps } => {
            a.mode("ConstantBitRate");
            a.set("ConstantBitRate", bps(kbps));
            a.note("Requires macOS 13 or later.");
        }
        ConstantQuality { level } | QualityCapped { level, .. } => {
            // An estimated AverageBitRate here starves quality mode.
            a.mode("Quality");
            a.set("Quality", level);
            a.note("Quality mode requires Apple silicon.");
            if let QualityCapped { peak_kbps, .. } = p.rate_control {
                a.mode("Quality + DataRateLimits");
                a.set("DataRateLimits", limit(peak_kbps));
            }
        }
    }
    a.set("RealTime", p.quality == QualityIntent::Draft);
    if p.quality == QualityIntent::Archive {
        a.set("AllowFrameReordering", true);
        a.note("AllowFrameReordering can increase output delay.");
    }
}

fn quantizer(level: f32, max: f32) -> f32 {
    ((1.0 - level) * max).round().clamp(0.0, max)
}

fn nvenc(a: &mut ActualSettings, p: &Plan) {
    use QualityIntent::*;
    use RateIntent::*;
    match p.rate_control {
        BitratePeak { kbps, peak_kbps } => {
            a.mode("VBR");
            a.set("averageBitRate", bps(kbps));
            a.set("maxBitRate", bps(peak_kbps));
            a.set("vbvBufferSize", bps(peak_kbps)); // one second
        }
        Cbr { kbps } => {
            a.mode("CBR");
            a.set("averageBitRate", bps(kbps));
        }
        ConstantQuality { level } | QualityCapped { level, .. } => {
            a.mode("VBR+CQ");
            // CQ zero asks the encoder to choose automatically. Keep
            // the entire quality range explicit, even at the top end.
            let max_cq = if p.codec == Codec::Av1 { 63.0 } else { 51.0 };
            a.set("cq", quantizer(level, max_cq).max(1.0));
            if let QualityCapped { peak_kbps, .. } = p.rate_control {
                a.set("maxBitRate", bps(peak_kbps));
            }
        }
    }
    let (preset, lookahead, aq, multipass) = match p.quality {
        Draft => ("P4", 0, false, "off"),
        Balanced => ("P6", 16, false, "qres"),
        Quality | Archive => ("P7", 31, true, "fullres"),
    };
    a.set("preset", preset);
    // SDK 13.1 bounds lookahead by 31 minus the B-picture count.
    // Pin an I/P structure rather than inheriting B pictures from a preset.
    a.set("frameIntervalP", 1);
    a.set("rc-lookahead", lookahead.min(p.keyint.saturating_sub(1)));
    a.set("spatialAQ", aq);
    a.set("temporalAQ", false);
    a.set("multipass", multipass);
}

fn onevpl(a: &mut ActualSettings, p: &Plan) {
    use QualityIntent::*;
    use RateIntent::*;
    let icq = |level| 1.0 + quantizer(level, 50.0);
    match p.rate_control {
        BitratePeak { kbps, peak_kbps } => {
            a.mode("VBR");
            a.set("TargetKbps", kbps);
            a.set("MaxKbps", peak_kbps);
        }
        Cbr { kbps } => {
            a.mode("CBR");
            a.set("TargetKbps", kbps);
        }
        ConstantQuality { level } => {
            if matches!(p.quality, Quality | Archive) {
                a.mode("LA-ICQ");
                a.note("Lookahead requires driver support and adds delay.");
            } else {
                a.mode("ICQ");
            }
            a.set("global_quality", icq(level));
        }
        QualityCapped { level, peak_kbps } => {
            a.mode("QVBR");
            a.set("QVBRQuality", icq(level));
            a.set("MaxKbps", peak_kbps);
        }
    }
    a.set(
        "TargetUsage",
        match p.quality {
            Draft => 7,
            Balanced => 4,
            Quality => 2,
            Archive => 1,
        },
    );
    a.set("LowPower", p.low_power);
    if p.low_power {
        a.note("Requires the low-power entrypoint.");
    }
}

fn amf(a: &mut ActualSettings, p: &Plan) -> Result<(), Refusal> {
    use QualityIntent::*;
    use RateIntent::*;
    match p.rate_control {
        BitratePeak { kbps, peak_kbps } => {
            a.mode("VBR-peak");
            a.set("TargetBitrate", bps(kbps));
            a.set("PeakBitrate", bps(peak_kbps));
        }
        Cbr { kbps } => {
            a.mode("CBR");
            a.set("TargetBitrate", bps(kbps));
        }
        ConstantQuality { level } => {
            a.mode("CQP (approximate)");
            a.approximate = true;
            for field in ["qp_i", "qp_p", "qp_b"] {
                a.set(field, quantizer(level, if p.codec == Codec::Av1 { 255.0 } else { 51.0 }));
            }
        }
        QualityCapped { .. } => return Err(Refusal::RateModeUnsupported),
    }
    a.set(
        "QualityPreset",
        match p.quality {
            Draft => "speed",
            Balanced => "balanced",
            Quality | Archive => "quality",
        },
    );
    Ok(())
}

/// Resolve the driver-dependent mode and whether it approximates the intent.
pub fn vaapi_rate_mode(driver_offers_icq: bool) -> (&'static str, bool) {
    if driver_offers_icq { ("ICQ", false) } else { ("CQP", true) }
}

fn vaapi(a: &mut ActualSettings, p: &Plan) {
    use RateIntent::*;
    match p.rate_control {
        BitratePeak { kbps, peak_kbps } => {
            a.mode("VBR");
            a.set("bits_per_second", bps(kbps));
            a.set("max_bps", bps(peak_kbps));
        }
        Cbr { kbps } => {
            a.mode("CBR");
            a.set("bits_per_second", bps(kbps));
        }
        ConstantQuality { level } => {
            a.mode("ICQ-or-CQP (driver caps required)");
            a.set("level", level);
            a.note("Echo the actual mode from VA config attributes. CQP is approximate.");
        }
        QualityCapped { level, peak_kbps } => {
            a.mode("QVBR");
            a.set("quality_factor", level);
            a.set("max_bps", bps(peak_kbps));
        }
    }
    a.set("low_power", p.low_power);
    a.set("quality_intent", format!("{:?}", p.quality));
}

/// Generational candidates for probing only. Limits are screening bounds,
/// never promises of throughput, session availability or driver support.
pub fn candidate_caps(backend: Backend, adapter: AdapterKey, driver: String) -> DeviceCaps {
    use Backend::*;
    use Chroma::*;
    use Codec::*;
    use Profile::*;
    use QualityIntent::*;

    let mut codecs = vec![];
    let mut add = |codec, profile, depth, chroma, alpha| {
        let mut rate_modes = vec![RateMode::BitratePeak, RateMode::Cbr, RateMode::ConstantQuality];
        if backend != Amf {
            rate_modes.push(RateMode::QualityCapped);
        }
        let mut colours = vec![Colour { primaries: 1, transfer: 1, matrix: 1, range: Range::Limited }];
        if profile == Main10 {
            colours.push(Colour { primaries: 9, transfer: 16, matrix: 9, range: Range::Limited });
        }
        let entry = CodecCaps {
            codec,
            profile,
            depth,
            chroma,
            alpha,
            min_size: [64, 64],
            max_size: [8192, 8192],
            alignment: [2, 2],
            max_rate: [120, 1],
            rate_modes,
            max_kbps: 1_000_000,
            max_keyint: 1000,
            qualities: vec![Draft, Balanced, Quality, Archive],
            colours,
            hdr_static: profile == Main10,
            low_power: false,
        };
        if matches!(backend, Qsv | Vaapi | Mock) {
            codecs.push(CodecCaps { low_power: true, ..entry.clone() });
        }
        codecs.push(entry);
    };
    add(H264, High, 8, Yuv420, false);
    add(Hevc, Main, 8, Yuv420, false);
    add(Hevc, Main10, 10, Yuv420, false);
    if backend != Vt {
        add(Av1, Main, 8, Yuv420, false);
        add(Av1, Main10, 10, Yuv420, false);
    }
    if backend == Vt {
        add(Hevc, Main, 8, Yuv420, true);
        add(Hevc, Main10, 10, Yuv420, true);
        for profile in [ProRes422, ProRes422Hq] {
            add(ProRes, profile, 10, Yuv422, false);
        }
        for profile in [ProRes4444, ProRes4444Xq] {
            for depth in [10, 12] {
                for alpha in [false, true] {
                    add(ProRes, profile, depth, Yuv444, alpha);
                }
            }
        }
    }
    if backend == Nvenc {
        add(H264, High, 10, Yuv420, false);
        for depth in [8, 10] {
            add(Hevc, Main444, depth, Yuv444, false);
        }
    }
    if matches!(backend, Nvenc | Qsv) {
        add(Hevc, Main42210, 10, Yuv422, false);
    }
    if matches!(backend, Qsv | Vaapi) {
        add(Vp9, Profile0, 8, Yuv420, false);
        add(Vp9, Profile2, 10, Yuv420, false);
    }
    if backend == Mock {
        add(Hevc, Main10, 10, Yuv420, true);
        add(Hevc, Main444, 10, Yuv444, false);
        add(ProRes, ProRes4444, 10, Yuv444, true);
    }
    DeviceCaps { backend, adapter, driver, codecs, max_w: 8192, max_h: 8192, sessions_free: None }
}
