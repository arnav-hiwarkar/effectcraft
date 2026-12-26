//! Advisory negotiation for one finished-frame sink. No adapter names, device
//! queries or allocation here. The caller still has to open an encoder and
//! reserve the actual slot. Rates must be measured on the same workload.

use super::{Codes420, RING_BYTES, RING_SLOTS, RgbaMode, Sink};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    S0,
    S1,
    S2,
    S3,
    S4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Unavailable,
    Deferred,
    Metal,
    Dx12,
    Vulkan,
    OtherNative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
    Vp9,
    Raw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
    Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    Limited,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chroma {
    Centre420,
    Left420,
    C422,
    C444,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Output {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub depth: u8,
    pub alpha: Option<effectcraft_project::render_queue::AlphaMode>,
    pub matrix: Matrix,
    pub range: Range,
    pub chroma: Chroma,
}

/// One probed, policy-approved hardware mode for this device. Only the
/// packed BT.709 limited, centred 4:2:0 inputs are negotiable here.
#[derive(Clone, Copy, Debug)]
pub struct Hardware {
    pub codec: Codec,
    pub input: Sink,
    pub max_width: u32,
    pub max_height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Software,
    PreferHardware,
    RequireHardware,
}

#[derive(Clone, Copy, Debug)]
pub struct Probe<'a> {
    pub backend: Backend,
    pub software: bool,
    pub max_texture: u32,
    /// Minimum of the storage binding and buffer size limits.
    pub max_buffer: u64,
    pub max_groups: u32,
    /// Available after other jobs and non-reclaimable caches.
    pub budget: u64,
    /// Measured compositor working set, excluding the packed ring.
    pub working_set: u64,
    pub composite_pixels_sec: Option<u64>,
    pub pack_pixels_sec: Option<u64>,
    pub cpu_pixels_sec: Option<u64>,
    pub hardware: &'a [Hardware],
}

impl Probe<'_> {
    // Serial composite and pack on one queue. Use integer arithmetic so a
    // missing measurement cannot be mistaken for an infinitely fast stage.
    fn pixels_sec(self) -> Option<u64> {
        let a = u128::from(self.composite_pixels_sec?);
        let b = u128::from(self.pack_pixels_sec?);
        Some((a * b / (a + b).max(1)) as u64)
    }

    pub fn tier(self) -> Tier {
        if self.software
            || matches!(self.backend, Backend::Unavailable | Backend::Deferred)
            || self.max_texture == 0
            || self.max_buffer == 0
            || self.max_groups == 0
            || self.budget == 0
            || self.composite_pixels_sec == Some(0)
            || self.pack_pixels_sec == Some(0)
        {
            return Tier::S0;
        }
        // Conservative policy bands at sustained HD, UHD and 8K at 30 fps.
        let rate = self.pixels_sec().unwrap_or(0);
        if rate >= 7680 * 4320 * 30 && self.budget >= 4 << 30 {
            Tier::S4
        } else if rate >= 3840 * 2160 * 30 && self.budget >= 2 << 30 {
            Tier::S3
        } else if rate >= 1920 * 1080 * 30 && self.budget >= 1 << 30 {
            Tier::S2
        } else {
            Tier::S1
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Segment {
    Cpu,
    Gpu,
    GpuWithHardwareEncode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    ReducePreview,
    TrimCaches,
    ReduceFlight,
    CpuFallback,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub output: Output,
    pub backend: Backend,
    pub tier: Tier,
    pub segment: Segment,
    pub reason: &'static str,
    pub sink: Sink,
    pub ring_bytes: u64,
    pub slots: usize,
    pub frames_in_flight: usize,
    pub readback_bytes: u64,
    /// Recommendations in order. No banded or zero-copy path is assumed.
    pub steps: Vec<Step>,
    pub rejected: Vec<(Segment, &'static str)>,
}

impl Receipt {
    pub fn bytes_per_pixel(&self) -> f64 {
        self.readback_bytes as f64 / (f64::from(self.output.width) * f64::from(self.output.height))
    }

    pub fn explain(&self) -> String {
        format!(
            "{:?} {:?} {:?} via {:?} to {:?} ({}) — {} frames in flight, {} slots, {} ring bytes, {:.3} B/px readback, steps {:?}, rejected {:?}",
            self.output,
            self.backend,
            self.tier,
            self.segment,
            self.sink,
            self.reason,
            self.frames_in_flight,
            self.slots,
            self.ring_bytes,
            self.bytes_per_pixel(),
            self.steps,
            self.rejected
        )
    }
}

impl Output {
    fn reference(self) -> Result<Sink, &'static str> {
        use effectcraft_project::render_queue::AlphaMode;
        if self.width == 0
            || self.height == 0
            || self.width.checked_next_multiple_of(8).is_none()
            || u64::from(self.width) * u64::from(self.height) > isize::MAX as u64 / 16
        {
            return Err("invalid or unaddressable dimensions");
        }
        if self.codec == Codec::Raw {
            if (self.matrix, self.range, self.chroma, self.depth) != (Matrix::Rgb, Range::Full, Chroma::C444, 8) {
                return Err("raw sink requires full-range 8-bit RGB 4:4:4");
            }
            return Ok(Sink::Rgba8(match self.alpha {
                Some(AlphaMode::Straight) => RgbaMode::Straight,
                Some(AlphaMode::Premultiplied) => RgbaMode::Premultiplied,
                None => RgbaMode::Over,
            }));
        }
        if self.matrix != Matrix::Bt709 {
            return Err("unsupported matrix");
        }
        if self.range != Range::Limited {
            return Err("unsupported range");
        }
        if self.chroma != Chroma::Centre420 {
            return Err("unsupported chroma or siting");
        }
        if self.alpha.is_some() && self.codec != Codec::Vp9 {
            return Err("codec cannot carry alpha");
        }
        if matches!(self.codec, Codec::H264 | Codec::Hevc) && (self.width | self.height) & 1 != 0 {
            return Err("H.264 and HEVC require even dimensions, cropping was not requested");
        }
        match (self.codec, self.depth) {
            (Codec::Vp9, 8) => Ok(match self.alpha {
                Some(mode) => Sink::Vp9Alpha { premultiplied: mode == AlphaMode::Premultiplied },
                None => Sink::I420(Codes420::EightMean),
            }),
            (_, 8) => Ok(Sink::I420(Codes420::Eight)),
            (Codec::Hevc | Codec::Av1, 10) => Ok(Sink::I420(Codes420::Ten)),
            _ => Err("unsupported code depth"),
        }
    }

    fn hardware(self, caps: &[Hardware]) -> Result<Sink, &'static str> {
        if self.alpha.is_some() || matches!(self.codec, Codec::Vp9 | Codec::Raw) {
            return Err("hardware input would change alpha or colour conversion");
        }
        if (self.width | self.height) & 1 != 0 {
            return Err("NV12 and P010 require even dimensions");
        }
        let sink = if self.depth == 10 { Sink::P010 } else { Sink::Nv12 };
        caps.iter()
            .any(|c| c.codec == self.codec && c.input == sink && self.width <= c.max_width && self.height <= c.max_height)
            .then_some(sink)
            .ok_or("no compatible probed hardware mode")
    }
}

pub fn negotiate(probe: Probe<'_>, output: Output, policy: Policy) -> Result<Receipt, &'static str> {
    let reference = output.reference()?;
    let tier = probe.tier();
    let mut plan = Receipt {
        output,
        backend: probe.backend,
        tier,
        segment: Segment::Cpu,
        reason: "CPU reference",
        sink: reference,
        ring_bytes: 0,
        slots: 0,
        frames_in_flight: 1,
        readback_bytes: 0,
        steps: vec![],
        rejected: vec![],
    };
    let hardware = if policy == Policy::Software { Err("software encoder requested") } else { output.hardware(probe.hardware) };
    let sink = match hardware {
        Ok(sink) => sink,
        Err(reason) if policy == Policy::RequireHardware => return Err(reason),
        Err(reason) => {
            plan.rejected.push((Segment::GpuWithHardwareEncode, reason));
            reference
        }
    };
    let (w, h) = (output.width, output.height);
    let bytes = sink.buffer_bytes(w, h).ok_or("unrepresentable packed frame")?;
    let working = probe.working_set.max(u64::from(w) * u64::from(h) * 16);
    let room = probe.budget.saturating_sub(working).min(RING_BYTES);
    let target = if tier == Tier::S1 { 2 } else { RING_SLOTS };
    let slots = (room / bytes / 2).min(target as u64) as usize;
    let slower = probe.pixels_sec().zip(probe.cpu_pixels_sec).is_some_and(|(gpu, cpu)| gpu <= cpu);
    let fallback = if tier == Tier::S0 {
        Some("software adapter or native GPU pack unavailable")
    } else if w.max(h) > probe.max_texture || bytes > probe.max_buffer || w.div_ceil(64).max(h.div_ceil(16)) > probe.max_groups {
        Some("frame exceeds GPU texture, storage or dispatch limits")
    } else if slots == 0 {
        Some("working set and one packed buffer pair exceed budget")
    } else if slower && policy != Policy::RequireHardware {
        Some("CPU matched or beat sustained composite and pack throughput")
    } else {
        None
    };
    if slots < target && tier != Tier::S0 {
        plan.steps.extend([Step::ReducePreview, Step::TrimCaches, Step::ReduceFlight]);
    }
    if let Some(reason) = fallback {
        if policy == Policy::RequireHardware {
            return Err(reason);
        }
        plan.reason = reason;
        plan.rejected.push((Segment::Gpu, reason));
        if hardware.is_ok() {
            plan.rejected.push((Segment::GpuWithHardwareEncode, reason));
        }
        plan.steps.push(Step::CpuFallback);
        return Ok(plan);
    }
    plan.segment = if hardware.is_ok() { Segment::GpuWithHardwareEncode } else { Segment::Gpu };
    plan.reason = if hardware.is_ok() {
        "compatible hardware mode requested"
    } else if probe.pixels_sec().zip(probe.cpu_pixels_sec).is_some() {
        "sustained composite and pack throughput beats CPU"
    } else {
        "fits device limits, throughput comparison unavailable"
    };
    plan.rejected.push((Segment::Cpu, plan.reason));
    if hardware.is_ok() {
        plan.rejected.push((Segment::Gpu, "hardware encoder selected by policy"));
    }
    plan.sink = sink;
    plan.readback_bytes = bytes;
    plan.ring_bytes = bytes * 2 * slots as u64;
    plan.slots = slots;
    plan.frames_in_flight = slots;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_project::render_queue::AlphaMode;

    fn probe() -> Probe<'static> {
        Probe {
            backend: Backend::Vulkan,
            software: false,
            max_texture: 16384,
            max_buffer: 128 << 20,
            max_groups: 65535,
            budget: 4 << 30,
            working_set: 256 << 20,
            composite_pixels_sec: None,
            pack_pixels_sec: None,
            cpu_pixels_sec: None,
            hardware: &[Hardware { codec: Codec::Hevc, input: Sink::P010, max_width: 7680, max_height: 4320 }],
        }
    }

    fn output() -> Output {
        Output {
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            depth: 10,
            alpha: None,
            matrix: Matrix::Bt709,
            range: Range::Limited,
            chroma: Chroma::Centre420,
        }
    }

    #[test]
    fn tier_needs_sustained_rates_and_memory() {
        let mut p = probe();
        assert_eq!(p.tier(), Tier::S1);
        p.pack_pixels_sec = Some(4_000_000_000);
        for (rate, expected) in [(100_000_000, Tier::S2), (400_000_000, Tier::S3), (2_000_000_000, Tier::S4)] {
            p.composite_pixels_sec = Some(rate);
            assert_eq!(p.tier(), expected);
        }
        p.budget = 512 << 20;
        assert_eq!(p.tier(), Tier::S1);
        p.software = true;
        assert_eq!(p.tier(), Tier::S0);
        assert_eq!(negotiate(p, output(), Policy::PreferHardware).unwrap().segment, Segment::Cpu);
        assert!(negotiate(p, output(), Policy::RequireHardware).is_err());
    }

    #[test]
    fn choose_the_whole_segment_and_keep_the_requested_codes() {
        let mut p = probe();
        let hw = negotiate(p, output(), Policy::PreferHardware).unwrap();
        assert_eq!((hw.segment, hw.sink), (Segment::GpuWithHardwareEncode, Sink::P010));
        assert_eq!(hw.bytes_per_pixel(), 3.0);
        assert_eq!(hw.explain(), negotiate(p, output(), Policy::PreferHardware).unwrap().explain());
        p.composite_pixels_sec = Some(100_000_000);
        p.pack_pixels_sec = Some(100_000_000);
        p.cpu_pixels_sec = Some(75_000_000);
        let cpu = negotiate(p, output(), Policy::Software).unwrap();
        assert_eq!((cpu.segment, cpu.readback_bytes, cpu.slots), (Segment::Cpu, 0, 0));
        p.cpu_pixels_sec = Some(10_000_000);
        let gpu = negotiate(p, output(), Policy::Software).unwrap();
        assert_eq!((gpu.segment, gpu.sink), (Segment::Gpu, Sink::I420(Codes420::Ten)));
        assert_eq!(gpu.readback_bytes, hw.readback_bytes);
    }

    #[test]
    fn pressure_counts_both_buffers_and_row_padding_before_admission() {
        let mut p = probe();
        let out = Output { codec: Codec::Av1, width: 3839, height: 2159, ..output() };
        let full = negotiate(p, out, Policy::PreferHardware).unwrap();
        assert!(!full.rejected.is_empty());
        assert!(full.bytes_per_pixel() > 3.0);
        assert!(negotiate(p, out, Policy::RequireHardware).is_err());
        p.budget = p.working_set + 2 * full.readback_bytes;
        let tight = negotiate(p, out, Policy::Software).unwrap();
        assert!(tight.slots < full.slots && tight.slots > 0);
        assert_eq!(tight.steps, [Step::ReducePreview, Step::TrimCaches, Step::ReduceFlight]);
        assert!(tight.ring_bytes + p.working_set <= p.budget);
        p.budget -= 1;
        let cpu = negotiate(p, out, Policy::Software).unwrap();
        assert_eq!(cpu.segment, Segment::Cpu);
        assert_eq!(cpu.output, out);
        assert_eq!(cpu.steps.last(), Some(&Step::CpuFallback));
    }

    #[test]
    fn limits_decline_hardware_without_changing_output() {
        for p in [
            Probe { max_texture: 2048, ..probe() },
            Probe { max_buffer: 1024, ..probe() },
            Probe { max_groups: 1, ..probe() },
            Probe { backend: Backend::Deferred, ..probe() },
        ] {
            assert!(negotiate(p, output(), Policy::RequireHardware).is_err());
            let plan = negotiate(p, output(), Policy::PreferHardware).unwrap();
            assert_eq!(plan.segment, Segment::Cpu);
            assert_eq!(plan.output, output());
            assert!(plan.explain().contains(plan.reason));
        }
        let eight = Output { depth: 8, ..output() };
        assert!(negotiate(probe(), eight, Policy::RequireHardware).is_err());
        let caps = [Hardware { input: Sink::Nv12, ..probe().hardware[0] }];
        let p = Probe { hardware: &caps, ..probe() };
        assert_eq!(negotiate(p, eight, Policy::RequireHardware).unwrap().sink, Sink::Nv12);
    }

    #[test]
    fn never_drop_alpha_change_colour_or_crop_to_fit() {
        let out = output();
        for bad in [
            Output { width: 0, ..out },
            Output { width: u32::MAX, height: u32::MAX, ..out },
            Output { matrix: Matrix::Bt2020, ..out },
            Output { range: Range::Full, ..out },
            Output { chroma: Chroma::Left420, ..out },
            Output { chroma: Chroma::C422, ..out },
            Output { depth: 12, ..out },
            Output { alpha: Some(AlphaMode::Straight), ..out },
            Output { codec: Codec::H264, depth: 8, width: 1919, ..out },
            Output { height: 2159, ..out },
        ] {
            assert!(negotiate(probe(), bad, Policy::PreferHardware).is_err());
        }
        let vp9 = Output { codec: Codec::Vp9, depth: 8, alpha: Some(AlphaMode::Premultiplied), width: 1919, ..out };
        let plan = negotiate(probe(), vp9, Policy::PreferHardware).unwrap();
        assert_eq!(plan.sink, Sink::Vp9Alpha { premultiplied: true });
        assert_eq!(plan.output, vp9);
        assert!(negotiate(probe(), vp9, Policy::RequireHardware).is_err());
    }
}
