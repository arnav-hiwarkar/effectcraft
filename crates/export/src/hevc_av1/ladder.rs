//! An AV1 bitrate ladder can borrow widened eight-bit samples. Each target
//! still submits a complete frame to its own continuous encoder.

use super::{Av1, Frame420, Packet, Pixels, Planes, VideoEncoder, Words};

#[derive(Clone, Copy)]
pub(crate) enum Input<'a> {
    Original(&'a Pixels),
    Widened(&'a Planes<u16>, (u32, u32)),
}

impl Av1<'_> {
    /// Called immediately after this tick's leader submission. A skipped
    /// display, a failed encode or another index cannot lend stale scratch.
    pub(crate) fn ladder_input<'a>(&'a self, pixels: &'a Pixels, index: u64) -> Input<'a> {
        if self.widened_at == Some(index) {
            Input::Widened(&self.planes.buf, (self.w, self.h))
        } else {
            Input::Original(pixels)
        }
    }

    pub(crate) fn encode_rendition(&mut self, input: Input<'_>, index: u64) -> Option<Packet> {
        let (p, size) = match input {
            Input::Original(pixels) => {
                let mut packets = self.encode(pixels, index).ok()?;
                return if packets.len() == 1 { packets.pop() } else { None };
            }
            Input::Widened(p, size) => (p, size),
        };
        self.widened_at = None;
        if self.bits != 8 || self.hold.is_some() || size != (self.w, self.h) {
            return None;
        }
        let (w, h) = (self.w as usize, self.h as usize);
        let uv = w.div_ceil(2) * h.div_ceil(2);
        if (p.y.len(), p.u.len(), p.v.len()) != (w * h, uv, uv) {
            return None;
        }
        let frame = craft_video::av1::Frame { y: &p.y, u: &p.u, v: &p.v, y_stride: w, uv_stride: w.div_ceil(2) };
        let packet = self.enc.encode(&frame).ok()?;
        Some(Packet { data: packet.data, key: packet.keyframe, cto: 0 })
    }
}

/// One allocation per unique scale, under its first encoder's reservation.
/// Keep the widened planes through a certified hold, replacing the packed
/// bytes instead of retaining both. Main10 already borrows native words.
#[derive(Default)]
pub(crate) struct Scaled {
    words: Words,
    original: Option<Pixels>,
    widened: Option<(u32, u32)>,
}

impl Scaled {
    pub(crate) fn clear(&mut self) {
        self.original = None;
        self.widened = None;
    }

    pub(crate) fn set(&mut self, pixels: Pixels, size: (u32, u32)) {
        self.clear();
        if let Pixels::Yuv420(_, frame @ Frame420::Bits8(_)) = &pixels {
            self.words.prepare(frame, None);
            self.widened = Some(size);
        } else {
            self.original = Some(pixels);
        }
    }

    pub(crate) fn input(&self) -> Option<Input<'_>> {
        match self.widened {
            Some(size) => Some(Input::Widened(&self.words.buf, size)),
            None => self.original.as_ref().map(Input::Original),
        }
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_project::render_queue::{OutputFormat, OutputModule};
    use effectcraft_raster::yuv::Codes420;
    use effectcraft_time::FrameRate;

    use super::*;
    use crate::encode::Codes;

    #[test]
    fn odd_ladder_chroma_follows_the_current_tick_and_preserves_each_rate_history() {
        let make = |w, h, bitrate_kbps| {
            let output = OutputModule { bitrate_kbps, keyframe_interval: 3, ..OutputModule::for_format(OutputFormat::Av1) };
            Av1::new(w, h, FrameRate::FPS_30, &output, Codes { primaries: 1, transfer: 1, matrix: 1 }).unwrap()
        };
        let mut leader = make(33, 25, 800);
        let mut borrower = make(33, 25, 100);
        let mut scaled = make(33, 25, 100);
        let mut reference = make(33, 25, 100);
        let mut transposed = make(25, 33, 100);
        let mut packed = Scaled::default();
        for index in 0..8 {
            let frame = || {
                let chroma = 17 * 13;
                let p = Planes { y: vec![100; 33 * 25], u: vec![32 + 23 * index as u8; chroma], v: vec![212 - 17 * index as u8; chroma] };
                Pixels::Yuv420(Codes420::Eight.into(), Frame420::Bits8(p))
            };
            let pixels = frame();
            leader.encode(&pixels, index).unwrap();
            assert!(matches!(leader.ladder_input(&pixels, index + 1), Input::Original(_)));
            let input = leader.ladder_input(&pixels, index);
            assert!(matches!(input, Input::Widened(..)));
            // Equal backing lengths are insufficient to authorize a stride.
            assert!(transposed.encode_rendition(input, index).is_none());
            packed.set(frame(), (33, 25));
            let expected = reference.encode(&pixels, index).unwrap().pop().unwrap();
            for actual in [borrower.encode_rendition(input, index), scaled.encode_rendition(packed.input().unwrap(), index)] {
                let actual = actual.unwrap();
                assert_eq!(actual.key, expected.key);
                assert_eq!(actual.data, expected.data);
            }
        }
        assert!(borrower.planes.buf.y.is_empty() && scaled.planes.buf.y.is_empty());
        packed.clear();
        assert!(packed.input().is_none());
    }
}
