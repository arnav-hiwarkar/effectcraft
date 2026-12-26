//! Build hvcC from the live encoder's Annex B parameter sets. The host
//! independently parses the full sets and slices before muxing.
use super::annex::{Bits, next_nal};
use super::avc::Sample;
use super::{Result, invalid};

#[derive(Default)]
pub(super) struct Headers {
    sets: [Vec<u8>; 3],
    config: Option<Config>,
    reorder: bool,
}

struct Config {
    ptl: [u8; 12],
    depth_minus8: u8,
    pps_id: u32,
    extra_bits: usize,
    output_flag: bool,
}

impl Config {
    fn parse([vps, sps, pps]: &[Vec<u8>; 3], [w, h]: [u32; 2], depth: u8, reorder: bool) -> Result<Self> {
        if [vps, sps, pps].iter().any(|set| set.len() < 3) {
            return Err(invalid("missing HEVC parameter set"));
        }
        let mut v = Bits::new(&vps[2..]);
        let mut s = Bits::new(&sps[2..]);
        let mut p = Bits::new(&pps[2..]);
        if v.get(4)? != s.get(4)? || v.get(2)? != 3 || v.get(6)? != 0 || v.get(4)? != 1 || s.get(4)? != 1 {
            return Err(invalid("expected matching single-layer HEVC VPS and SPS"));
        }

        // No sub-layer PTLs. Copy the unescaped general profile, tier,
        // compatibility flags, constraint flags and level verbatim.
        let mut ptl = [0; 12];
        for byte in &mut ptl {
            *byte = s.get(8)? as u8;
        }
        let sps_id = s.ue()?;
        if !matches!((ptl[0], depth), (1, 8) | (2, 10)) || ptl[5] & 0x40 != 0 || sps_id > 15 || s.ue()? != 1 {
            return Err(invalid("expected progressive 4:2:0 HEVC Main or Main 10, Main tier"));
        }
        let (cw, ch) = (s.ue()?, s.ue()?);
        let crop = if s.get(1)? != 0 { [s.ue()?, s.ue()?, s.ue()?, s.ue()?] } else { [0; 4] };
        if !(w..=w.next_multiple_of(64)).contains(&cw)
            || !(h..=h.next_multiple_of(64)).contains(&ch)
            || !cw.is_multiple_of(2)
            || !ch.is_multiple_of(2)
            || crop != [0, (cw - w) / 2, 0, (ch - h) / 2]
        {
            return Err(invalid("wrong HEVC coded size or crop"));
        }
        let depth_minus8 = depth - 8;
        if s.ue()? != u32::from(depth_minus8) || s.ue()? != u32::from(depth_minus8) || s.ue()? > 12 {
            return Err(invalid("wrong HEVC bit depth or picture order width"));
        }
        s.get(1)?; // sub_layer_ordering_info_present_flag, only one layer
        let buffering = s.ue()?;
        let limit = s.ue()?;
        if limit > buffering || limit != u32::from(reorder) {
            return Err(invalid("HEVC reorder limit differs from the negotiated lead"));
        }
        let pps_id = p.ue()?;
        if pps_id > 63 || p.ue()? != sps_id {
            return Err(invalid("invalid HEVC PPS reference"));
        }
        p.get(1)?; // dependent_slice_segments_enabled_flag
        let output_flag = p.get(1)? != 0;
        let extra_bits = p.get(3)? as usize;
        Ok(Self { ptl, depth_minus8, pps_id, output_flag, extra_bits })
    }

    fn slice(&self, bytes: &[u8], idr: bool, reorder: bool) -> Result<bool> {
        let mut b = Bits::new(bytes);
        if b.get(1)? == 0 {
            return Err(invalid("expected first HEVC slice"));
        }
        if idr {
            b.get(1)?; // no_output_of_prior_pics_flag
        }
        if b.ue()? != self.pps_id {
            return Err(invalid("unknown HEVC slice PPS"));
        }
        b.get(self.extra_bits)?;
        let ty = b.ue()?;
        let predicted_b = reorder && !idr && ty == 0;
        if (!predicted_b && ty != (if idr { 2 } else { 1 })) || (self.output_flag && b.get(1)? == 0) {
            return Err(invalid("unexpected HEVC slice type or hidden picture"));
        }
        Ok(predicted_b)
    }
}

impl Headers {
    pub fn new(reorder: bool) -> Self {
        Self { reorder, ..Self::default() }
    }

    pub fn record(&self) -> Result<Vec<u8>> {
        let cfg = self.config.as_ref().ok_or_else(|| invalid("missing HEVC configuration"))?;
        let mut record = vec![1];
        record.extend_from_slice(&cfg.ptl);
        // Unknown segmentation and parallelism, 4:2:0, no average frame
        // rate hint, one nested temporal layer, four-byte NAL lengths.
        let depth = 0xf8 | cfg.depth_minus8;
        record.extend_from_slice(&[0xf0, 0, 0xfc, 0xfd, depth, depth, 0, 0, 0x0f, 3]);
        for (kind, set) in (32..=34).zip(&self.sets) {
            record.extend_from_slice(&[0x80 | kind, 0, 1]);
            record.extend_from_slice(&(set.len() as u16).to_be_bytes());
            record.extend_from_slice(set);
        }
        Ok(record)
    }

    pub fn sample(&mut self, packet: &[u8], size: [u32; 2], depth: u8) -> Result<Sample> {
        let mut data = Vec::with_capacity(packet.len());
        let mut slice_len = 0;
        let mut key = None;
        let mut b = false;
        let mut rest = packet;
        let mut count = 0;
        while !rest.is_empty() {
            count += 1;
            let nal = next_nal(&mut rest)?;
            if count > 128 || nal.len() < 3 || nal[0] & 0x81 != 0 || nal[1] != 1 {
                return Err(invalid("invalid HEVC NAL header, layer or count"));
            }
            let kind = nal[0] >> 1;
            match kind {
                32..=34 => {
                    let set = &mut self.sets[usize::from(kind - 32)];
                    if key.is_some() || nal.len() > 4096 || (!set.is_empty() && set.as_slice() != nal) {
                        return Err(invalid("invalid or changed HEVC parameter set"));
                    }
                    if set.is_empty() {
                        set.extend_from_slice(nal);
                    }
                    continue;
                }
                0 | 1 | 19 | 20 if key.is_none() => {
                    let idr = matches!(kind, 19 | 20);
                    if self.config.is_none() {
                        if !idr {
                            return Err(invalid("expected HEVC IDR before predicted pictures"));
                        }
                        self.config = Some(Config::parse(&self.sets, size, depth, self.reorder)?);
                    }
                    let cfg = self.config.as_ref().ok_or_else(|| invalid("missing HEVC configuration"))?;
                    b = cfg.slice(&nal[2..], idr, self.reorder)?;
                    slice_len = nal.len();
                    key = Some(idr);
                }
                35 | 39 if key.is_none() => {}
                40 if key.is_some() => {}
                38 => {}
                _ => return Err(invalid("unsupported HEVC NAL or extra slice")),
            }
            data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            data.extend_from_slice(nal);
        }
        Ok(Sample { data, slice_len, b, key: key.ok_or_else(|| invalid("missing HEVC picture"))? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: [u32; 2] = [128, 128];

    // Original, hand-assembled syntax prefixes for this parser only.
    // One layer, VPS/SPS/PPS zero, escaped PTL, one IDR slice.
    fn probe(profile: u8, depth: u8) -> Vec<u8> {
        with_order(profile, depth, "1")
    }

    fn with_order(profile: u8, depth: u8, limit: &str) -> Vec<u8> {
        let mut bytes = vec![0, 0, 1, 0x40, 1, 0x0c, 1, 0xff, 0xff, 0, 0, 1, 0x42, 1, 1, profile, 0x20, 0, 0, 3, 0, 0x90, 0, 0, 3, 0, 0, 3, 0, 120];
        // id=0, chroma=1, width=height=128, no crop. Then both
        // depths, POC width, one ordering entry and the supplied reorder limit.
        let code = if depth == 10 { "011" } else { "1" };
        let edge = "000000010000001";
        let syntax = format!("1010{edge}{edge}0{code}{code}11010{limit}1");
        for chunk in syntax.as_bytes().chunks(8) {
            let mut byte = 0;
            for (i, bit) in chunk.iter().enumerate() {
                byte |= (bit - b'0') << (7 - i);
            }
            bytes.push(byte);
        }
        bytes.extend_from_slice(&[0, 0, 1, 0x44, 1, 0xc1, 0, 0, 1, 0x26, 1, 0xae]);
        bytes
    }

    #[test]
    fn hvcc_is_derived_from_unescaped_ptl_but_contains_original_nals() {
        for (profile, depth) in [(1, 8), (2, 10)] {
            let packet = probe(profile, depth);
            let mut h = Headers::default();
            let sample = h.sample(&packet, SIZE, depth).unwrap();
            assert!(sample.key);
            assert_eq!(sample.data, [0, 0, 0, 3, 0x26, 1, 0xae]);
            let record = h.record().unwrap();
            assert_eq!(&record[1..13], &[profile, 0x20, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 120]);
            assert_eq!((record[17] & 7, record[18] & 7), (depth - 8, depth - 8));
            let mut arrays = &record[23..];
            let mut rest = packet.as_slice();
            for kind in 32..=34 {
                let nal = next_nal(&mut rest).unwrap();
                assert_eq!(&arrays[..3], &[0x80 | kind, 0, 1]);
                let len = usize::from(u16::from_be_bytes([arrays[3], arrays[4]]));
                assert_eq!(&arrays[5..5 + len], nal);
                arrays = &arrays[5 + len..];
            }
            assert!(arrays.is_empty());
            assert!(!h.sample(&[0, 0, 1, 2, 1, 0xd4], SIZE, depth).unwrap().key);
        }
    }

    #[test]
    fn auxiliary_nals_cannot_fake_a_coded_slice_length_change() {
        let mut headers = Headers::default();
        let mut packet = probe(1, 8);
        let base = headers.sample(&packet, SIZE, 8).unwrap();
        // Suffix SEI. The sample grows while the IDR is unchanged.
        packet.extend_from_slice(&[0, 0, 1, 80, 1, 0x80]);
        let extra = headers.sample(&packet, SIZE, 8).unwrap();
        assert!(extra.data.len() > base.data.len());
        assert_eq!(extra.slice_len, base.slice_len);
    }

    #[test]
    fn main_and_main10_b_slices_need_a_matching_sps_reorder_limit() {
        for (profile, depth) in [(1, 8), (2, 10)] {
            let idr = with_order(profile, depth, "010");
            assert!(Headers::default().sample(&idr, SIZE, depth).is_err());
            assert!(Headers::new(true).sample(&probe(profile, depth), SIZE, depth).is_err());
            let mut h = Headers::new(true);
            assert!(h.sample(&idr, SIZE, depth).unwrap().key);
            let b = h.sample(&[0, 0, 1, 0, 1, 0xf0], SIZE, depth).unwrap();
            assert!(b.b && !b.key);
        }
    }

    #[test]
    fn reject_wrong_profile_depth_geometry_and_ambiguous_pictures() {
        assert!(Headers::default().sample(&probe(1, 10), SIZE, 10).is_err());
        assert!(Headers::default().sample(&probe(2, 8), SIZE, 10).is_err());
        let packet = probe(2, 10);
        assert!(Headers::default().sample(&packet, [126, 128], 10).is_err());
        let mut h = Headers::default();
        h.sample(&packet, SIZE, 10).unwrap();
        for bad in [
            vec![0, 0, 1, 0x2a, 1, 0xae], // CRA
            vec![0, 0, 1, 2, 1, 0xf0],    // B
            vec![0, 0, 1, 2, 1, 0xd4].repeat(2),
            vec![0, 0, 1, 0x44, 1, 0xc3, 0, 0, 1, 2, 1, 0xd4],
        ] {
            assert!(h.sample(&bad, SIZE, 10).is_err());
        }
    }
}
