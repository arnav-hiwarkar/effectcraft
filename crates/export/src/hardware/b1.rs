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

use super::{HardwareCodec, HardwareRequest, Headers, Packet, Readback, headers::Slices, next_nal, picture};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Idr,
    P,
    B,
}

// A single AVC slice begins with first_mb_in_slice = ue(0), a one bit.
// The next ue is slice_type. P is 0 or 5, B is 1 or 6. All four codes
// fit in that first byte. The full header has already been parsed.
fn avc_prediction(first: u8) -> Option<Kind> {
    if first >> 6 == 0b11 || first >> 2 == 0b100110 {
        Some(Kind::P)
    } else if first >> 4 == 0b1010 || first >> 2 == 0b100111 {
        Some(Kind::B)
    } else {
        None
    }
}

fn kind(mut data: &[u8], hevc: Option<&SliceHeader>) -> Result<Kind, String> {
    let mut found = None;
    while !data.is_empty() {
        let nal = next_nal(&mut data).ok_or("broken trial sample")?;
        let byte = *nal.first().ok_or("empty trial NAL")?;
        let slice = if let Some(slice) = hevc {
            match byte >> 1 {
                19 | 20 => Kind::Idr,
                0 | 1 if slice.is_b() => Kind::B,
                0 | 1 if !slice.is_intra() => Kind::P,
                0..=31 => return Err("unsupported HEVC picture in B1 trial".into()),
                _ => continue,
            }
        } else {
            match byte & 31 {
                5 => Kind::Idr,
                1 => nal.get(1).copied().and_then(avc_prediction).ok_or("expected AVC P or B picture")?,
                _ => continue,
            }
        };
        if found.replace(slice).is_some() {
            return Err("multiple slices in B1 trial".into());
        }
    }
    found.ok_or_else(|| "missing B1 picture".into())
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
            let slices = headers.parse_slices(data, &mut output, None, i != 0)?;
            if kind(data, slices.hevc.as_ref())? != want || slices.hevc.as_ref().is_some_and(|s| s.poc_lsb != poc) {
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
        self.observe(packet, slices.hevc.as_ref(), rate, poc)
    }

    fn observe(&mut self, packet: &Packet, slice: Option<&SliceHeader>, rate: [u32; 2], poc: i32) -> Result<(), String> {
        let prediction = kind(&packet.data, slice)?;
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
        let mut packet = Packet { data: vec![0, 0, 0, 2, 1, 0b1100_0000], key: false, cto: 2002 };
        let rate = [30000, 1001];
        output.order.accept(Kind::Idr, 1001, 1001, 0).unwrap();
        output.observe(&packet, None, rate, 4).unwrap();
        assert!(output.drained().is_err());
        packet.cto = 0;
        assert!(output.observe(&packet, None, rate, 2).is_err());
        packet.data[5] = 0b1010_0000;
        for wrong in [0, 4, 6] {
            assert!(output.observe(&packet, None, rate, wrong).is_err());
        }
        output.observe(&packet, None, rate, 2).unwrap();
        output.drained().unwrap();
        assert_eq!(output.b_pictures, 1);
        packet.cto = 1001;
        assert!(output.observe(&packet, None, rate, 6).is_err());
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

    fn pictures(codec: HardwareCodec) -> (HardwareRequest, Headers, Vec<Vec<u8>>) {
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
            cfg.slices = 1;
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
        let (_, headers) = r.configuration(&config, 1, false).unwrap();
        (r, headers, data)
    }

    #[test]
    fn recovery_idr_resets_wrapped_hevc_order_without_restarting_movie_time() {
        let (mut r, mut headers, data) = pictures(HardwareCodec::Hevc);
        let mut readback = Readback::default();
        let mut key = headers.parse_slices(&data[0], &mut readback, None, false).unwrap();
        let mut inter = headers.parse_slices(&data[1], &mut readback, None, true).unwrap();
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
        let key = headers.parse_slices(&data[0], &mut readback, None, false).unwrap().hevc.unwrap();
        let mut anchor = headers.parse_slices(&data[1], &mut readback, None, true).unwrap().hevc.unwrap();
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
        let mut key = headers.parse_slices(&data[0], &mut readback, None, false).unwrap();
        let mut inter = headers.parse_slices(&data[1], &mut readback, None, true).unwrap();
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
                let slices = headers.parse_slices(&packet.data, &mut readback, None, i != 0).unwrap();
                samples.b1.as_mut().unwrap().movie(&packet, &headers, &slices, r.rate)
            };
            feed(0, 0).unwrap();
            feed(1, 1001).unwrap();
            assert!(feed(1, 2002).unwrap_err().contains("coded picture order"));
        }
    }

    #[test]
    fn both_avc_slice_type_encodings_distinguish_future_anchors_from_b_pictures() {
        for first in [0b1100_0000, 0b1001_1011] {
            assert!(avc_prediction(first) == Some(Kind::P));
        }
        for first in [0b1010_1111, 0b1001_1100] {
            assert!(avc_prediction(first) == Some(Kind::B));
        }
        assert!(avc_prediction(0b1011_0000).is_none());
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
