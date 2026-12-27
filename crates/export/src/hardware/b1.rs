//! Independent readback for the one-B VBR trial. The bridge supplies
//! length-prefixed samples in decoding order. Keep probe bytes out of
//! movie rate observations.
use std::collections::VecDeque;

use craft_video::hevc::decode::slice::SliceHeader;

use super::{HardwareCodec, HardwareRequest, Headers, Packet, Readback, next_nal, picture};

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
        let expected = [(Kind::Idr, 0), (Kind::P, 2), (Kind::B, 1), (Kind::Idr, 0)];
        for (i, (data, (want, poc))) in samples.iter().zip(expected).enumerate() {
            if picture(self.codec, data)? != (want == Kind::Idr) {
                return Err("missing or unexpected IDR in B1 probe".into());
            }
            let slice = headers.parse(data, &mut output, None, i != 0)?;
            if kind(data, slice.as_ref())? != want || slice.is_some_and(|s| s.poc_lsb != poc) {
                return Err("expected IDR, future P, reordered B and forced IDR in B1 probe".into());
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Output {
    b_pictures: u64,
    rate: RateWindow,
}

impl Output {
    pub(super) fn observe(&mut self, packet: &Packet, slice: Option<&SliceHeader>, rate: [u32; 2]) -> Result<(), String> {
        let step = i64::from(rate[1]);
        let offset = i64::from(packet.cto);
        match kind(&packet.data, slice)? {
            Kind::Idr if offset == step => {}
            Kind::P if offset == step || offset == 2 * step => {}
            Kind::B if offset == 0 => self.b_pictures += 1,
            _ => return Err("B1 movie slice disagrees with its presentation time".into()),
        }
        self.rate.window(packet.data.len(), rate);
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
    use super::{Kind, Output, Packet, RateWindow, avc_prediction};

    #[test]
    fn reordered_movie_requires_the_b_slice_on_the_early_display_tick() {
        let mut output = Output::default();
        let mut packet = Packet { data: vec![0, 0, 0, 2, 1, 0b1100_0000], key: false, cto: 2002 };
        let rate = [30000, 1001];
        output.observe(&packet, None, rate).unwrap();
        packet.cto = 0;
        assert!(output.observe(&packet, None, rate).is_err());
        packet.data[5] = 0b1010_0000;
        output.observe(&packet, None, rate).unwrap();
        assert_eq!(output.b_pictures, 1);
        packet.cto = 1001;
        assert!(output.observe(&packet, None, rate).is_err());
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
