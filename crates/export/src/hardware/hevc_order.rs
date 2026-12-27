//! Recover timestamps for a closed, constant-rate HEVC stream without a
//! container clock. The sample index alone is only a decoding ordinal.

use craft_video::hevc::decode::dpb::PocState;

use super::{HardwareCodec, HardwarePacket, HardwareRequest, Headers, Readback, Samples, picture};

impl HardwareRequest {
    /// Check one independently drained, zero-origin, low-delay shot before
    /// the caller can retain or mux it. This cannot prove pixel fidelity.
    pub fn closed_shot_entry(&self, config: &[u8], packets: &[HardwarePacket]) -> Result<super::SampleEntry, String> {
        if !matches!(self.codec, HardwareCodec::Av1 | HardwareCodec::Hevc)
            || self.quality.is_some()
            || self.rate.contains(&0)
            || !(1..=100_000).contains(&self.keyint)
            || !(1..=u64::from(self.keyint)).contains(&self.frames)
            || self.frames != packets.len() as u64
        {
            return Err("invalid closed shot clock, format or length".into());
        }
        let (mut entry, headers) = self.configuration(config, 0, false)?;
        let mut poc = PocState::default();
        let mut readback = Readback::default();
        for (index, packet) in packets.iter().enumerate() {
            let at = index as i64 * i64::from(self.rate[1]);
            let key = index == 0;
            if packet.pts != at || packet.dts != at || packet.key != key || picture(self.codec, &packet.data)? != key {
                return Err("shot needs exactly one initial sync sample and consecutive local times".into());
            }
            let slice = headers.parse(&packet.data, &mut readback, None, false)?;
            if let Headers::Hevc { sps, .. } = &headers {
                let slice = slice.ok_or("missing HEVC shot slice")?;
                let order = poc.compute(&slice, sps.max_poc_lsb(), key);
                if sps.max_sub_layers_minus1 != 0 || slice.is_b() || order != index as i32 {
                    return Err("reordered or layered HEVC shot".into());
                }
                poc.update(&slice, order);
            }
        }
        super::tag_nclx_limited(&mut entry, super::Codes { primaries: self.primaries, transfer: self.transfer, matrix: self.matrix });
        Ok(entry)
    }
}

/// One visible picture per sample, no leading pictures, POC zero at
/// each IDR and unit increments in presentation order within each group.
pub struct HevcOrder {
    headers: Headers,
    poc: PocState,
    timing: Samples,
    saw_reordered_b: bool,
}

impl HevcOrder {
    /// Start with the movie's validated hvcC. The SPS bound fixes the
    /// entire track's edit, including an incomplete final group.
    pub fn new(request: &HardwareRequest, config: &[u8]) -> Result<Self, String> {
        let (_, headers) = request.configuration(config, 0, false)?;
        let Headers::Hevc { sps, .. } = &headers else { return Err("expected HEVC".into()) };
        let lead = sps.max_num_reorder;
        if !(1..=8).contains(&lead)
            || sps.max_sub_layers_minus1 != 0
            || lead >= sps.max_dec_pic_buffering
            || request.rate.contains(&0)
            || !(1..=100_000).contains(&request.keyint)
            || !(1..=10_000_000).contains(&request.frames)
            || u64::from(lead) * u64::from(request.rate[1]) > i32::MAX as u64 / 2
        {
            return Err("unsupported HEVC reorder depth, key interval or clock".into());
        }
        let mut timing = Samples::new(request, lead);
        // The caller supplies the movie length. Export separately checks
        // against the actual submission count as each packet arrives.
        timing.submitted = request.frames;
        Ok(Self { headers, poc: PocState::default(), timing, saw_reordered_b: false })
    }

    pub fn reorder(&self) -> u32 {
        self.timing.reorder as u32
    }

    pub fn saw_reordered_b(&self) -> bool {
        self.saw_reordered_b
    }

    /// Accept in decoding order. Fail closed on duplicates, gaps at an
    /// IDR, POC outside the group, or a timestamp before decoding.
    pub fn packet(&mut self, data: Vec<u8>) -> Result<HardwarePacket, String> {
        let key = picture(HardwareCodec::Hevc, &data)?;
        let slice = self.headers.parse(&data, &mut Readback::default(), None, self.timing.taken != 0)?.ok_or("missing HEVC slice")?;
        let Headers::Hevc { sps, .. } = &self.headers else { return Err("expected HEVC".into()) };
        let poc = self.poc.compute(&slice, sps.max_poc_lsb(), key);
        let ordinal = self.timing.taken;
        let packet = from_poc(&mut self.timing, data, key, poc)?;
        self.saw_reordered_b |= slice.is_b() && packet.pts != ordinal * self.timing.den;
        self.poc.update(&slice, poc);
        Ok(packet)
    }

    pub fn complete(&self) -> Result<(), String> {
        self.timing.complete()
    }
}

fn from_poc(timing: &mut Samples, data: Vec<u8>, key: bool, poc: i32) -> Result<HardwarePacket, String> {
    if poc < 0 || i64::from(poc) >= timing.keyint || (key && poc != 0) {
        return Err("picture order outside the closed HEVC group".into());
    }
    let start = if key { timing.taken } else { timing.last_key };
    let pts = (start + i64::from(poc)) * timing.den;
    let dts = (timing.taken - timing.reorder) * timing.den;
    let checked = timing.one(HardwarePacket { data, pts, dts, key })?;
    Ok(HardwarePacket { data: checked.data, pts, dts, key })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hierarchical_group_and_short_tail_restart_poc_but_never_restart_dts() {
        let r = HardwareRequest {
            codec: HardwareCodec::Hevc,
            bit_depth: 8,
            quality: None,
            frames: 12,
            width: 128,
            height: 128,
            rate: [30000, 1001],
            bitrate_kbps: 1000,
            keyint: 9,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        };
        let mut timing = Samples::new(&r, 3);
        timing.submitted = r.frames;
        let mut shown = Vec::new();
        for (i, poc) in [0, 8, 4, 2, 1, 3, 6, 5, 7, 0, 2, 1].into_iter().enumerate() {
            let key = poc == 0;
            let data = vec![0, 0, 0, 3, if key { 0x26 } else { 0x02 }, 1, 0x80];
            let packet = from_poc(&mut timing, data, key, poc).unwrap();
            assert_eq!(packet.dts, (i as i64 - 3) * 1001);
            assert!(packet.pts >= packet.dts);
            shown.push(packet.pts / 1001);
        }
        timing.complete().unwrap();
        assert_eq!(shown, [0, 8, 4, 2, 1, 3, 6, 5, 7, 9, 11, 10]);
    }
}
