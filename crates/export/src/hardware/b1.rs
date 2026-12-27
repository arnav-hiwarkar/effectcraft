//! Independent readback for the one-B VBR trial. The bridge supplies
//! length-prefixed samples in decoding order. Keep probe bytes out of
//! movie rate observations.
use std::collections::VecDeque;
use std::sync::Arc;

use craft_video::h264::decode::slice::PocState as AvcPoc;
use craft_video::hevc::decode::{
    dpb::{Dpb, OutputMeta, PocState as HevcPoc},
    params::Sps,
    slice::SliceHeader,
};

use super::{HardwareCodec, HardwarePacket, HardwareRequest, Headers, Packet, Readback, Samples, headers::Slices, picture};

impl Samples {
    /// The key flag and absolute DTS = (n - 1) * den have been checked.
    /// The MP4 edit removes one frame of delay, so the only legal CTOs
    /// show n, n + 1 (future anchor), or n - 1 (its missing partner).
    pub(super) fn one_b1(&mut self, p: HardwarePacket) -> Result<Packet, String> {
        let n = self.taken;
        let phase = n % self.keyint;
        if phase == 0 && !p.key {
            return Err("missing scheduled B1 IDR".into());
        }
        let offset = p.pts.checked_sub(p.dts).and_then(|v| i32::try_from(v).ok()).ok_or("B1 composition offset overflow")?;
        let cto = i64::from(offset);
        if p.key && (self.whole_to != n || cto != self.den) {
            return Err("B1 presentation order crosses a key frame".into());
        }
        if n as u64 >= self.submitted {
            return Err("B1 sample precedes frame submission".into());
        }
        if self.whole_to != n {
            // Only an anchor at n can leave this hole. Its arrival
            // already established that both frames were submitted.
            if cto != 0 {
                return Err("missing B1 partner at the previous presentation time".into());
            }
            self.whole_to = n + 1;
        } else if cto == self.den {
            self.whole_to = n + 1;
        } else if cto == 2 * self.den {
            // Extra IDRs must never move the absolute scheduled cuts.
            if phase == self.keyint - 1 || (n + 1) as u64 >= self.submitted {
                return Err("B1 anchor crosses a scheduled IDR or submitted range".into());
            }
            // Leave whole_to at n until the B arrives, even across batches.
        } else {
            return Err("invalid B1 presentation time".into());
        }
        self.taken += 1;
        Ok(Packet { data: p.data, key: p.key, cto: offset })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Idr,
    P,
    B,
}

// The slice parser has already checked the single VCL requirement.
// Both forms of AVC slice_type (individual and all slices) are legal.
fn avc_prediction(slice_type: u32) -> Option<Kind> {
    match slice_type {
        0 | 5 => Some(Kind::P),
        1 | 6 => Some(Kind::B),
        _ => None,
    }
}

fn kind(slices: &Slices) -> Result<Kind, String> {
    if let Some(slice) = &slices.avc {
        return match (slice.idr, slice.slice_type_raw) {
            (true, 2 | 7) => Ok(Kind::Idr),
            (true, _) => Err("expected AVC I slice at B1 IDR".into()),
            (false, raw) => avc_prediction(raw).ok_or_else(|| "expected AVC P or B picture".into()),
        };
    }
    let slice = slices.hevc.as_ref().ok_or("missing B1 picture")?;
    match slice.nal.nal_type {
        19 | 20 => Ok(Kind::Idr),
        0 | 1 if slice.is_b() => Ok(Kind::B),
        0 | 1 if !slice.is_intra() => Ok(Kind::P),
        _ => Err("unsupported HEVC picture in B1 trial".into()),
    }
}

impl HardwareRequest {
    /// Verify the four complete probe samples after the bridge client
    /// has checked the signed DTS and presentation permutation.
    pub fn validate_b1_probe(&self, config: &[u8], samples: &[Vec<u8>; 4]) -> Result<(), String> {
        if self.quality.is_some() || self.bitrate_kbps == 0 || self.keyint < 3 || self.codec == HardwareCodec::Av1 {
            return Err("B1 requires H.264 or HEVC bitrate control and at least three pictures per group".into());
        }
        let (_, headers) = self.configuration(config, 1, false)?;
        if let Headers::Hevc { sps, .. } = &headers
            && sps.max_num_reorder != 1
        {
            return Err("HEVC probe disagrees with the one-frame lead".into());
        }
        let mut output = Readback::default();
        let mut order = Order::default();
        let expected = [(Kind::Idr, 0, 1), (Kind::P, 2, 2), (Kind::B, 1, 0), (Kind::Idr, 0, 1)];
        for (i, (data, (want, poc, offset))) in samples.iter().zip(expected).enumerate() {
            if picture(self.codec, data)? != (want == Kind::Idr) {
                return Err("missing or unexpected IDR in B1 probe".into());
            }
            let slices = headers.parse_b1(data, &mut output, i != 0)?;
            if kind(&slices)? != want || slices.hevc.as_ref().is_some_and(|s| s.poc_lsb != poc) {
                return Err("expected IDR, future P, reordered B and forced IDR in B1 probe".into());
            }
            let coded = order.decode(&headers, &slices)?;
            order.accept(want, offset, 1, coded)?;
        }
        Ok(())
    }
}

/// Replay the decoder's reference marking and output decisions with
/// unit-valued pictures. No pixel buffers or per-GOP history are needed.
#[derive(Default)]
struct HevcBuffer {
    pictures: Dpb<()>,
    shown: Option<i32>,
}

impl HevcBuffer {
    fn push(&mut self, sps: &Sps, slice: &SliceHeader, poc: i32) -> Result<(), String> {
        let limit = sps.max_dec_pic_buffering as usize;
        if !(1..=16).contains(&limit) || sps.max_num_reorder > 1 || sps.max_num_reorder as usize >= limit {
            return Err("invalid HEVC B1 picture buffer limits".into());
        }
        let dpb = &mut self.pictures;
        dpb.max_dec_pic_buffering = limit;
        dpb.max_num_reorder = sps.max_num_reorder as usize;
        dpb.max_latency = match sps.max_latency_increase_plus1 {
            0 => 0,
            n => n.checked_add(sps.max_num_reorder).ok_or("HEVC B1 latency overflow")? - 1,
        };
        let mut out = Vec::new();
        if slice.nal.is_idr() {
            // The parser has already forbidden dropping prior output.
            // At most one picture remains to emit from the old group.
            dpb.flush(&mut out);
            out.clear();
            self.shown = None;
        } else {
            // apply_rps uses signed POC arithmetic. Bound derived values
            // before resolving even the entries marked for later use.
            let modulus = sps.max_poc_lsb();
            if poc < 0
                || slice.st_rps.s0.iter().chain(&slice.st_rps.s1).any(|&(delta, _)| poc.checked_add(delta).is_none())
                || slice.lt.iter().any(|&(_, _, present, cycles)| present && cycles > (i32::MAX / modulus) as u32)
            {
                return Err("HEVC B1 reference picture order overflow".into());
            }
            let mut missing = false;
            dpb.apply_rps(slice, poc, modulus, false, &mut |_| missing = true).map_err(|e| e.to_string())?;
            if missing {
                return Err("missing HEVC B1 reference picture".into());
            }
            dpb.bump_before_decode(&mut out);
            if dpb.entries.len() >= limit {
                return Err("HEVC B1 references leave no room for the next picture".into());
            }
            // A full buffer can force an anchor out before its B even
            // when the POC sequence and composition offsets are legal.
            if self.shown.is_some_and(|prev| prev >= poc) || out.iter().any(|prev| prev.poc >= poc) {
                return Err("HEVC B1 coded picture order would move output backward".into());
            }
        }
        let vui = sps.vui.clone().unwrap_or_default();
        let meta = OutputMeta {
            pts: i64::from(poc),
            key: slice.nal.is_idr(),
            crop: sps.crop_rect(),
            full_range: vui.full_range,
            colour_primaries: vui.colour_primaries,
            transfer_characteristics: vui.transfer_characteristics,
            matrix_coefficients: vui.matrix_coefficients,
            sar: vui.sar,
            bit_depth: sps.bit_depth_luma,
            draft: false,
        };
        dpb.insert((), poc, true, Arc::new(meta), &mut out);
        if let Some(last) = out.last() {
            self.shown = Some(last.poc);
        }
        Ok(())
    }
}

/// POC wraps in the bitstream. Compare the decoder's reconstructed values
/// in display order without assuming a fixed number of POC units per frame.
#[derive(Default)]
struct Order {
    avc: AvcPoc,
    avc_ref_num: u32,
    hevc: HevcPoc,
    hevc_buffer: HevcBuffer,
    last: Option<i32>,
    future: Option<i32>,
}

impl Order {
    fn decode(&mut self, headers: &Headers, slices: &Slices) -> Result<i32, String> {
        match headers {
            Headers::Avc { sps, .. } => {
                let slice = slices.avc.as_ref().ok_or("missing AVC B1 slice")?;
                if slice.has_mmco5() {
                    return Err("unsupported AVC picture order reset within a B1 group".into());
                }
                // A gap makes a decoder infer missing references before
                // computing POC. B1 requires a complete reference sequence,
                // including when the SPS permits gap concealment.
                if slice.idr {
                    if slice.frame_num != 0 {
                        return Err("AVC B1 IDR did not reset frame_num".into());
                    }
                } else {
                    let next = (self.avc_ref_num + 1) % sps.max_frame_num();
                    if slice.frame_num != next && (slice.nal_ref_idc != 0 || slice.frame_num != self.avc_ref_num) {
                        return Err("AVC B1 coded picture order has a discontinuous reference frame_num".into());
                    }
                }
                let poc = self.avc.compute(slice, sps);
                self.avc.update(slice, &poc);
                if slice.nal_ref_idc != 0 {
                    self.avc_ref_num = slice.frame_num;
                }
                Ok(poc.frame())
            }
            Headers::Hevc { sps, .. } => {
                let slice = slices.hevc.as_ref().ok_or("missing HEVC B1 slice")?;
                // Only a temporal-layer-zero IDR replaces prevTid0Pic.
                // Otherwise decoding from the cut and decoding through it
                // can use different high bits after a POC wrap.
                let tid = slice.nal.temporal_id;
                if u32::from(tid) > sps.max_sub_layers_minus1 || (slice.nal.is_idr() && tid != 0) {
                    return Err("invalid HEVC B1 temporal layer for picture order".into());
                }
                let modulus = sps.max_poc_lsb();
                if self.hevc.prev_tid0_poc > i32::MAX - modulus && !slice.nal.is_irap() {
                    return Err("HEVC B1 picture order overflow".into());
                }
                let poc = self.hevc.compute(slice, modulus, slice.nal.is_irap());
                self.hevc_buffer.push(sps, slice, poc)?;
                self.hevc.update(slice, poc);
                Ok(poc)
            }
            Headers::Av1 { .. } => Err("unexpected AV1 B1 stream".into()),
        }
    }

    fn accept(&mut self, kind: Kind, offset: i64, step: i64, poc: i32) -> Result<(), String> {
        // A future P leaves one earlier presentation tick outstanding,
        // even if it was the last packet in a submission reply.
        match (self.future, kind) {
            (None, Kind::Idr) if offset == step => self.last = Some(poc),
            (None, Kind::P) if self.last.is_some_and(|last| last < poc) && offset == step => self.last = Some(poc),
            (None, Kind::P) if self.last.is_some_and(|last| i64::from(poc) - i64::from(last) >= 2) && offset == 2 * step => self.future = Some(poc),
            (Some(next), Kind::B) if offset == 0 && self.last.is_some_and(|last| last < poc && poc < next) => {
                self.last = self.future.take();
            }
            _ => return Err("B1 coded picture order disagrees with presentation time".into()),
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Output {
    b_pictures: u64,
    rate: RateWindow,
    order: Order,
}

impl Output {
    pub(super) fn movie(&mut self, packet: &Packet, headers: &Headers, slices: &Slices, rate: [u32; 2]) -> Result<(), String> {
        let poc = self.order.decode(headers, slices)?;
        self.observe(packet, slices, rate, poc)
    }

    fn observe(&mut self, packet: &Packet, slices: &Slices, rate: [u32; 2], poc: i32) -> Result<(), String> {
        let prediction = kind(slices)?;
        self.order.accept(prediction, i64::from(packet.cto), i64::from(rate[1]), poc)?;
        self.b_pictures += u64::from(prediction == Kind::B);
        self.rate.window(packet.data.len(), rate);
        Ok(())
    }

    pub(super) fn drained(&self) -> Result<(), String> {
        if self.order.future.is_some() {
            return Err("missing B1 picture after the final future anchor".into());
        }
        Ok(())
    }

    pub(super) fn append(&self, text: &mut String) {
        text.push_str(&format!(", {} reordered B pictures in movie", self.b_pictures));
        if let Some((peak, span)) = self.rate.peak() {
            text.push_str(&format!(", {peak} bit/s highest {span}-sample decode window"));
        }
    }
}

#[derive(Default)]
pub(super) struct RateWindow {
    sizes: VecDeque<usize>,
    bytes: u128,
    peak: Option<u128>,
}

impl RateWindow {
    // At fractional rates use the true duration of ceil(fps) samples.
    // A short movie has no complete window. This is a decode-order
    // payload measurement, independent of the requested VBV envelope.
    pub(super) fn window(&mut self, size: usize, [num, den]: [u32; 2]) {
        if den == 0 {
            return;
        }
        let n = num.div_ceil(den) as usize;
        if !(1..=240).contains(&n) {
            return;
        }
        if self.sizes.len() == n
            && let Some(old) = self.sizes.pop_front()
        {
            self.bytes -= old as u128;
        }
        self.sizes.push_back(size);
        self.bytes += size as u128;
        if self.sizes.len() == n {
            let bps = self.bytes * 8 * u128::from(num) / (n as u128 * u128::from(den));
            self.peak = Some(self.peak.unwrap_or_default().max(bps));
        }
    }

    pub(super) fn peak(&self) -> Option<(u128, usize)> {
        self.peak.map(|bps| (bps, self.sizes.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{HardwarePacket, Samples};
    use super::{HardwareCodec, HardwareRequest, Headers, HevcBuffer, Kind, Order, Output, Packet, RateWindow, Readback, avc_prediction};

    #[test]
    fn reordered_movie_requires_the_b_slice_on_the_early_display_tick() {
        let mut output = Output::default();
        let (_, headers, data) = pictures(HardwareCodec::H264);
        let mut packet = Packet { data: data[1].clone(), key: false, cto: 2002 };
        let mut slices = headers.parse_b1(&packet.data, &mut Readback::default(), true).unwrap();
        let rate = [30000, 1001];
        output.order.accept(Kind::Idr, 1001, 1001, 0).unwrap();
        output.observe(&packet, &slices, rate, 4).unwrap();
        assert!(output.drained().is_err());
        packet.cto = 0;
        assert!(output.observe(&packet, &slices, rate, 2).is_err());
        slices.avc.as_mut().unwrap().slice_type_raw = 1;
        for wrong in [0, 4, 6] {
            assert!(output.observe(&packet, &slices, rate, wrong).is_err());
        }
        output.observe(&packet, &slices, rate, 2).unwrap();
        output.drained().unwrap();
        assert_eq!(output.b_pictures, 1);
        packet.cto = 1001;
        assert!(output.observe(&packet, &slices, rate, 6).is_err());
    }

    #[test]
    fn short_tails_and_extra_idrs_close_only_after_the_pending_b() {
        let mut out = Output::default();
        let step = 1001;
        out.order.accept(Kind::Idr, step, step, 0).unwrap();
        out.drained().unwrap();
        out.order.accept(Kind::P, step, step, 2).unwrap();
        out.drained().unwrap();
        assert!(out.order.accept(Kind::P, step * 2, step, 3).is_err());
        out.order.accept(Kind::P, step * 2, step, 7).unwrap();
        assert!(out.order.accept(Kind::Idr, step, step, 0).is_err());
        assert!(out.order.accept(Kind::P, step, step, 8).is_err());
        assert!(out.drained().is_err());
        out.order.accept(Kind::B, 0, step, 4).unwrap();
        assert!(out.order.accept(Kind::P, step, step, 6).is_err());
        out.order.accept(Kind::Idr, step, step, 0).unwrap();
        out.order.accept(Kind::P, step * 2, step, 2).unwrap();
        out.order.accept(Kind::B, 0, step, 1).unwrap();
        out.drained().unwrap();
    }

    fn encoded_pictures(codec: HardwareCodec, avc_slices: usize) -> (HardwareRequest, Vec<u8>, Vec<Vec<u8>>) {
        use craft_video::{h264, hevc};

        let r = HardwareRequest {
            codec,
            bit_depth: 8,
            quality: None,
            frames: 3,
            width: 64,
            height: 64,
            rate: [30000, 1001],
            bitrate_kbps: 1000,
            keyint: 8,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        };
        let (config, data) = if codec == HardwareCodec::H264 {
            let mut cfg = h264::EncoderConfig::new(64, 64, 30000, 1001);
            cfg.format = h264::PacketFormat::LengthPrefixed;
            cfg.color = h264::ColorConfig { primaries: 1, transfer: 1, matrix: 1, full_range: false };
            cfg.bframes = 0;
            cfg.slices = avc_slices;
            cfg.scenecut = false;
            let mut enc = h264::Encoder::new(cfg).unwrap();
            let frame = h264::YuvFrame { y: &[64; 4096], u: &[128; 1024], v: &[128; 1024], y_stride: 64, uv_stride: 32 };
            let mut packets = enc.try_encode(&frame, 0).unwrap();
            packets.extend(enc.try_encode(&frame, 1001).unwrap());
            packets.extend(enc.flush());
            (enc.avcc(), packets.into_iter().map(|p| p.data).collect::<Vec<_>>())
        } else {
            let mut cfg = hevc::EncoderConfig::new(64, 64, 30000, 1001);
            (cfg.colour_primaries, cfg.transfer_characteristics, cfg.matrix_coeffs) = (1, 1, 1);
            let mut enc = hevc::Encoder::new(cfg).unwrap();
            let frame = hevc::Frame { y: &[64; 4096], u: &[128; 1024], v: &[128; 1024], y_stride: 64, uv_stride: 32 };
            (enc.hvcc(), vec![enc.encode(&frame).unwrap().data, enc.encode(&frame).unwrap().data])
        };
        (r, config, data)
    }

    fn pictures(codec: HardwareCodec) -> (HardwareRequest, Headers, Vec<Vec<u8>>) {
        let (r, config, data) = encoded_pictures(codec, 1);
        let (_, headers) = r.configuration(&config, 1, false).unwrap();
        (r, headers, data)
    }

    #[test]
    fn fractional_b1_tables_keep_one_edit_across_extra_idrs_and_wide_durations() {
        use craft_media::isobmff::{Brand, Edit, Mp4Writer, TrackConfig, WriteSample, WriterOptions, open};

        // Scale both sides of 30000/1001 to cross 2^32 ticks in a
        // small table. Exercise mux metadata only, with I/P payloads.
        let (mut r, config, data) = encoded_pictures(HardwareCodec::H264, 1);
        r.rate = [300_000_000, 10_010_000];
        r.keyint = 7;
        r.frames = 62 * 7 + 3;
        let [scale, step] = r.rate;
        let duration = r.frames * u64::from(step);
        let (entry, _) = r.configuration(&config, 1, false).unwrap();
        let mut track = TrackConfig::new(entry, scale);
        track.edits = vec![Edit { segment_duration: duration, media_time: i64::from(step), media_rate: 0x10000 }];
        let mut opts = WriterOptions::new(Brand::Mp4);
        opts.movie_timescale = scale;
        let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), opts).unwrap();
        let video = mux.add_track(track).unwrap();
        let mut samples = Samples::new(&r, 1);
        samples.b1 = Some(Output::default());
        samples.submitted = r.frames;
        let display = |n: i64| n / 7 * 7 + [0, 2, 1, 3, 5, 4, 6][(n % 7) as usize];
        for n in 0..r.frames as i64 {
            let key = matches!(n % 7, 0 | 3);
            let pts = display(n) * i64::from(step);
            let dts = (n - 1) * i64::from(step);
            let packet = samples.one(HardwarePacket { data: data[usize::from(!key)].clone(), key, pts, dts }).unwrap();
            mux.write_sample(video, WriteSample { data: &packet.data, duration: step, composition_offset: packet.cto, is_sync: packet.key }).unwrap();
        }
        samples.complete().unwrap();
        let bytes = mux.finish().unwrap().into_inner();
        let movie = open(bytes.as_slice()).unwrap();
        let video = &movie.tracks[0];
        assert_eq!(video.tkhd_duration, duration);
        assert_eq!(video.samples.len() as u64, r.frames);
        for (i, sample) in video.samples.iter().enumerate() {
            let time = display(i as i64) * i64::from(step);
            assert_eq!(sample.dts, i as i64 * i64::from(step));
            assert_eq!(sample.pts + video.edit_offset, time);
            assert_eq!(sample.is_sync, matches!(i % 7, 0 | 3));
            assert_eq!(video.sample_at_presentation_time(time), Some(i));
            assert_eq!(video.sync_sample_before(i), i / 7 * 7 + if i % 7 >= 3 { 3 } else { 0 });
        }
    }

    #[test]
    fn b1_timing_rejects_an_overlong_swap_before_slice_readback() {
        let (r, _, data) = pictures(HardwareCodec::H264);
        let start = |submitted| {
            let mut samples = Samples::new(&HardwareRequest { frames: submitted, ..r }, 1);
            samples.b1 = Some(Output::default());
            samples.submitted = submitted;
            samples.one(HardwarePacket { data: data[0].clone(), key: true, pts: 0, dts: -1001 }).unwrap();
            samples
        };
        let inter = |pts, dts| HardwarePacket { data: data[1].clone(), key: false, pts, dts };
        // A general permutation window can hold 0,3,1,2 with one
        // entry ahead. B1 permits only adjacent swaps.
        assert!(start(4).one(inter(3003, 0)).is_err());
        assert!(start(2).one(inter(2002, 0)).is_err());
        assert!(start(3).one(inter(2001, 0)).is_err());
        let mut split = start(4);
        split.one(inter(2002, 0)).unwrap();
        assert!(split.one(inter(3003, 1001)).is_err());
        assert!(split.one(HardwarePacket { data: data[0].clone(), key: true, pts: 2002, dts: 1001 }).is_err());
    }

    #[test]
    fn recovery_idr_resets_wrapped_hevc_order_without_restarting_movie_time() {
        let (mut r, mut headers, data) = pictures(HardwareCodec::Hevc);
        let mut readback = Readback::default();
        let mut key = headers.parse_b1(&data[0], &mut readback, false).unwrap();
        let mut inter = headers.parse_b1(&data[1], &mut readback, true).unwrap();
        // Exercise many wraps and a legal higher layer in a short test.
        let Headers::Hevc { sps, .. } = &mut headers else { unreachable!() };
        let sps = std::sync::Arc::make_mut(sps);
        sps.log2_max_poc_lsb = 4;
        sps.max_sub_layers_minus1 = 1;
        let limit = sps.max_dec_pic_buffering as usize;
        let mut order = Order::default();
        r.keyint = 100_000;
        r.frames = 1026;
        let mut samples = Samples::new(&r, 1);
        samples.submitted = r.frames;
        samples.b1 = Some(Output::default());
        let packet = |index: i64, key: bool| HardwarePacket {
            data: data[usize::from(!key)].clone(),
            key,
            pts: index * 1001,
            dts: (index - 1) * 1001,
        };
        for n in 0..1025 {
            let idr = n == 0 || n == 1024;
            let local = n % 1024;
            if n == 1024 {
                key.hevc.as_mut().unwrap().nal.temporal_id = 1;
                assert!(order.decode(&headers, &key).is_err());
                key.hevc.as_mut().unwrap().nal.temporal_id = 0;
            }
            inter.hevc.as_mut().unwrap().poc_lsb = local % 16;
            let poc = order.decode(&headers, if idr { &key } else { &inter }).unwrap();
            assert_eq!(poc, local as i32);
            assert!(order.hevc_buffer.pictures.entries.len() <= limit);
            let p = samples.one(packet(i64::from(n), idr)).unwrap();
            order.accept(if idr { Kind::Idr } else { Kind::P }, i64::from(p.cto), 1001, poc).unwrap();
        }
        inter.hevc.as_mut().unwrap().poc_lsb = 1;
        inter.hevc.as_mut().unwrap().nal.temporal_id = 2;
        assert!(order.decode(&headers, &inter).is_err());
        inter.hevc.as_mut().unwrap().nal.temporal_id = 1;
        assert_eq!(order.decode(&headers, &inter).unwrap(), 1);
        assert!(samples.one(packet(1, false)).is_err());
        let mut replay = packet(1025, false);
        replay.pts = 1001;
        assert!(samples.one(replay).is_err());
        samples.one(packet(1025, false)).unwrap();
        samples.complete().unwrap();
    }

    #[test]
    fn hevc_reference_marking_must_leave_room_to_show_the_b_before_its_anchor() {
        let (_, headers, data) = pictures(HardwareCodec::Hevc);
        let mut readback = Readback::default();
        let key = headers.parse_b1(&data[0], &mut readback, false).unwrap().hevc.unwrap();
        let mut anchor = headers.parse_b1(&data[1], &mut readback, true).unwrap().hevc.unwrap();
        let Headers::Hevc { sps, .. } = headers else { unreachable!() };
        let mut sps = (*sps).clone();
        sps.max_num_reorder = 1;
        let mut b = anchor.clone();
        b.slice_type = craft_video::hevc::decode::slice::SliceType::B;
        b.nal.nal_type = 0;
        anchor.poc_lsb = 2;
        anchor.st_rps.s0 = vec![(-2, true)];
        let start = |limit| {
            let mut config = sps.clone();
            config.max_dec_pic_buffering = limit;
            let mut buffer = HevcBuffer::default();
            buffer.push(&config, &key, 0).unwrap();
            buffer.push(&config, &anchor, 2).unwrap();
            (buffer, config)
        };
        // B uses only the IDR. Releasing the future anchor as a
        // reference still leaves it pending for display.
        let (mut tight, config) = start(2);
        assert!(tight.push(&config, &b, 1).unwrap_err().contains("backward"));
        b.st_rps.s1 = vec![(1, true)];
        let (mut full, config) = start(2);
        assert!(full.push(&config, &b, 1).unwrap_err().contains("no room"));
        let (mut ok, config) = start(3);
        ok.push(&config, &b, 1).unwrap();
        assert_eq!(ok.shown, Some(1));
        ok.push(&config, &key, 0).unwrap();
        // The old B at POC 1 is gone. An unused entry can be absent,
        // but asking the next anchor to predict from it must fail.
        let mut stale = anchor.clone();
        stale.st_rps.s0.insert(0, (-1, false));
        ok.push(&config, &stale, 2).unwrap();
        ok.push(&config, &key, 0).unwrap();
        stale.st_rps.s0[0].1 = true;
        assert!(ok.push(&config, &stale, 2).unwrap_err().contains("missing"));
    }

    #[test]
    fn avc_reference_numbers_wrap_only_on_references_and_restart_at_the_cut() {
        let (_, mut headers, data) = pictures(HardwareCodec::H264);
        let mut readback = Readback::default();
        let mut key = headers.parse_b1(&data[0], &mut readback, false).unwrap();
        let mut inter = headers.parse_b1(&data[1], &mut readback, true).unwrap();
        let Headers::Avc { sps, .. } = &mut headers else { unreachable!() };
        sps.log2_max_frame_num = 4;
        let mut order = Order::default();
        order.decode(&headers, &key).unwrap();
        for n in 1..=33 {
            for num in [(n - 1) % 16, n % 16] {
                let slice = inter.avc.as_mut().unwrap();
                slice.frame_num = num;
                slice.nal_ref_idc = 0;
                order.decode(&headers, &inter).unwrap();
            }
            inter.avc.as_mut().unwrap().nal_ref_idc = 1;
            order.decode(&headers, &inter).unwrap();
        }
        inter.avc.as_mut().unwrap().frame_num = 3;
        assert!(order.decode(&headers, &inter).is_err());
        key.avc.as_mut().unwrap().frame_num = 2;
        assert!(order.decode(&headers, &key).is_err());
        key.avc.as_mut().unwrap().frame_num = 0;
        order.decode(&headers, &key).unwrap();
        inter.avc.as_mut().unwrap().frame_num = 1;
        order.decode(&headers, &inter).unwrap();
    }

    #[test]
    fn fresh_timestamps_cannot_hide_a_repeated_coded_picture() {
        // Use ordinary I/P tails. The third packet repeats the second
        // picture under a new, otherwise valid PTS and DTS.
        for codec in [HardwareCodec::H264, HardwareCodec::Hevc] {
            let (r, headers, data) = pictures(codec);
            let mut readback = Readback::default();
            let mut samples = Samples::new(&r, 1);
            samples.submitted = r.frames;
            samples.b1 = Some(Output::default());
            let mut feed = |i: usize, pts: i64| {
                let packet = samples.one(HardwarePacket { data: data[i].clone(), key: i == 0, pts, dts: pts - 1001 }).unwrap();
                let slices = headers.parse_b1(&packet.data, &mut readback, i != 0).unwrap();
                samples.b1.as_mut().unwrap().movie(&packet, &headers, &slices, r.rate)
            };
            feed(0, 0).unwrap();
            feed(1, 1001).unwrap();
            assert!(feed(1, 2002).unwrap_err().contains("coded picture order"));
        }
    }

    #[test]
    fn b1_short_and_escaped_long_hevc_headers_match_full_readback() {
        use craft_media::bitstream::{BitWriter, escape_rbsp};
        use std::sync::Arc;

        let (r, mut headers, _) = pictures(HardwareCodec::Hevc);
        let Headers::Hevc { sps, sets } = &mut headers else { unreachable!() };
        Arc::make_mut(sps).height = 16_384;
        Arc::make_mut(sets.get_mut(&0).unwrap()).entropy_coding_sync = true;
        // Synthetic IDR headers with zero or many wavefront entry
        // points. Escapes inside the offset array cross the short read.
        for rows in [0, 255] {
            let mut w = BitWriter::new();
            w.write_bit(true);
            w.write_bit(false);
            w.write_ue(0);
            w.write_ue(2);
            w.write_se(0);
            w.write_ue(rows);
            if rows != 0 {
                w.write_ue(15);
                for _ in 0..rows {
                    w.write_bits(0, 16);
                }
            }
            w.rbsp_trailing();
            let mut nal = vec![0x28, 1];
            nal.extend(escape_rbsp(&w.finish()));
            let sample = |nal: &[u8]| [(nal.len() as u32).to_be_bytes().as_slice(), nal].concat();
            assert!(headers.parse_b1(&sample(&nal), &mut Readback::default(), false).is_err());
            nal.extend([0x55; 4096]);
            let packet = sample(&nal);
            let (mut fast, mut full) = (Readback::default(), Readback::default());
            let actual = headers.parse_b1(&packet, &mut fast, false).unwrap().hevc.unwrap();
            let expected = headers.parse(&packet, &mut full, None, false).unwrap().unwrap();
            assert_eq!(actual.entry_points, expected.entry_points);
            assert_eq!(actual.data_offset, expected.data_offset);
            assert_eq!(fast.summary(1, r.rate), full.summary(1, r.rate));
        }
    }

    #[test]
    fn b1_rejects_a_second_slice_even_when_it_belongs_to_the_same_picture() {
        let (r, config, data) = encoded_pictures(HardwareCodec::H264, 2);
        let (_, headers) = r.configuration(&config, 1, false).unwrap();
        let mut output = Readback::default();
        for sample in data {
            super::picture(r.codec, &sample).unwrap();
            headers.validate(&sample, &mut output, None).unwrap();
            assert!(headers.parse_b1(&sample, &mut output, false).is_err());
        }
    }

    #[test]
    fn both_avc_slice_type_encodings_distinguish_future_anchors_from_b_pictures() {
        let prediction = |first| {
            let body = [first];
            let mut bits = craft_media::bitstream::BitReader::new(&body);
            assert_eq!(bits.read_ue().unwrap(), 0);
            avc_prediction(bits.read_ue().unwrap())
        };
        for first in [0b1100_0000, 0b1001_1011] {
            assert!(prediction(first) == Some(Kind::P));
        }
        for first in [0b1010_1111, 0b1001_1100] {
            assert!(prediction(first) == Some(Kind::B));
        }
        assert!(prediction(0b1011_0000).is_none());
    }

    #[test]
    fn fractional_rate_peak_slides_across_windows_and_excludes_partial_tails() {
        let mut output = RateWindow::default();
        for _ in 0..29 {
            output.window(1001, [30000, 1001]);
        }
        assert!(output.peak.is_none());
        output.window(1001, [30000, 1001]);
        assert_eq!(output.peak, Some(240000));
        output.window(2002, [30000, 1001]);
        assert_eq!(output.peak, Some(248000));
        output.window(1, [30000, 1001]);
        assert_eq!(output.peak, Some(248000));
    }
}
