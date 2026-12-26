//! One Annex B access unit per checked framecrc record. The host independently
//! parses the full parameter sets and slice headers before accepting the movie.
use super::annex::{Bits, next_nal};
use super::{Result, invalid};

#[derive(Default)]
pub(super) struct Headers {
    sps: Vec<u8>,
    pps: Vec<u8>,
    pps_id: u32,
    reorder: bool,
}

pub(super) struct Sample {
    pub data: Vec<u8>,
    pub slice_len: usize,
    pub key: bool,
    pub b: bool,
}

impl Headers {
    pub fn new(reorder: bool) -> Self {
        Self { reorder, ..Self::default() }
    }

    pub fn record(&self) -> Result<Vec<u8>> {
        let profile = self.sps.get(1..4).ok_or_else(|| invalid("missing SPS"))?;
        let mut record = vec![1, profile[0], profile[1], profile[2], 0xff, 0xe1];
        for (i, set) in [&self.sps, &self.pps].into_iter().enumerate() {
            if set.is_empty() {
                return Err(invalid("missing parameter set"));
            }
            record.extend_from_slice(&(set.len() as u16).to_be_bytes());
            record.extend_from_slice(set);
            if i == 0 {
                record.push(1);
            }
        }
        // High profile, 4:2:0, 8-bit, no SPS extensions.
        record.extend_from_slice(&[0xfd, 0xf8, 0xf8, 0]);
        Ok(record)
    }

    pub fn sample(&mut self, packet: &[u8], size: [u32; 2]) -> Result<Sample> {
        let mut data = Vec::with_capacity(packet.len());
        let mut slice_len = 0;
        let mut key = None;
        let mut b = false;
        let mut rest = packet;
        let mut count = 0;
        while !rest.is_empty() {
            count += 1;
            let nal = next_nal(&mut rest)?;
            if count > 128 || nal.len() < 2 || nal[0] & 0x80 != 0 {
                return Err(invalid("invalid AVC NAL header or count"));
            }
            let kind = nal[0] & 31;
            match kind {
                7 | 8 => {
                    if key.is_some() || nal[0] & 0x60 == 0 || nal.len() > 4096 {
                        return Err(invalid("invalid parameter set"));
                    }
                    let set = if kind == 7 { &mut self.sps } else { &mut self.pps };
                    if !set.is_empty() && set.as_slice() != nal {
                        return Err(invalid("parameter sets changed midstream"));
                    }
                    if set.is_empty() {
                        set.extend_from_slice(nal);
                    }
                    continue;
                }
                1 | 5 => {
                    if self.sps.is_empty() || self.pps.is_empty() || key.is_some() || nal.len() < 5 {
                        return Err(invalid("expected one complete slice per picture"));
                    }
                    if kind == 5 {
                        let sps_id = validate_sps(&self.sps[1..], size, self.reorder)?;
                        let mut pps = Bits::new(&self.pps[1..]);
                        self.pps_id = pps.ue()?;
                        if self.pps_id > 255 || pps.ue()? != sps_id || nal[0] & 0x60 == 0 {
                            return Err(invalid("invalid IDR or PPS reference"));
                        }
                    }
                    let mut slice = Bits::new(&nal[1..]);
                    let first = slice.ue()?;
                    let ty = slice.ue()?;
                    b = self.reorder && kind == 1 && matches!(ty, 1 | 6);
                    let allowed = b || matches!((kind, ty), (5, 2 | 7) | (1, 0 | 5));
                    if first != 0 || !allowed || slice.ue()? != self.pps_id {
                        return Err(invalid("unsupported slice type, boundary or PPS"));
                    }
                    slice_len = nal.len();
                    key = Some(kind == 5);
                }
                6 | 9 if key.is_none() => {}
                12 => {}
                _ => return Err(invalid("unsupported AVC NAL")),
            }
            data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            data.extend_from_slice(nal);
        }
        Ok(Sample { data, slice_len, b, key: key.ok_or_else(|| invalid("missing coded picture"))? })
    }
}

fn validate_sps(bytes: &[u8], [width, height]: [u32; 2], reorder: bool) -> Result<u32> {
    let mut b = Bits::new(bytes);
    let profile = b.get(8)?;
    b.get(16)?; // constraint flags and level
    let id = b.ue()?;
    if profile != 100 || id > 31 || b.ue()? != 1 || b.ue()? != 0 || b.ue()? != 0 || b.get(2)? != 0 {
        return Err(invalid("expected High 8-bit 4:2:0 without custom scaling matrices"));
    }
    if b.ue()? > 12 {
        return Err(invalid("invalid frame number width"));
    }
    match b.ue()? {
        0 if b.ue()? <= 12 => {}
        2 if !reorder => {}
        _ => return Err(invalid("unsupported picture order mode")),
    }
    b.ue()?; // reference frames
    b.get(1)?;
    if b.ue()? != width.div_ceil(16) - 1 || b.ue()? != height.div_ceil(16) - 1 || b.get(1)? != 1 {
        return Err(invalid("wrong coded size or field pictures"));
    }
    b.get(1)?;
    let crop = if b.get(1)? == 1 { [b.ue()?, b.ue()?, b.ue()?, b.ue()?] } else { [0; 4] };
    if crop != [0, (width.next_multiple_of(16) - width) / 2, 0, (height.next_multiple_of(16) - height) / 2] {
        return Err(invalid("wrong display crop"));
    }
    if b.get(1)? == 1 {
        if b.get(1)? == 1 && b.get(8)? == 255 {
            b.get(32)?;
        }
        if b.get(1)? == 1 {
            b.get(1)?;
        }
        if b.get(1)? == 1 {
            b.get(3)?;
            if b.get(1)? != 0 || (b.get(1)? == 1 && b.get(24)? != 0x010101) {
                return Err(invalid("expected limited Rec. 709"));
            }
        }
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Hand-written header prefixes for these tests only, without slice data.
    // Progressive 8-bit 128x128, POC mode 2, parameter sets zero.
    const PROBE: &[u8] = &[
        0, 0, 0, 1, 0x67, 100, 0, 30, 0xac, 0xb4, 0x10, 0x23, 0x20,
        0, 0, 1, 0x68, 0xe0,
        0, 0, 1, 0x65, 0xb8, 1, 2, 3,
    ];

    #[test]
    fn annex_b_keeps_configuration_out_of_movie_samples() {
        let mut headers = Headers::default();
        let first = headers.sample(PROBE, [128, 128]).unwrap();
        assert!(first.key);
        assert_eq!(first.data, [0, 0, 0, 5, 0x65, 0xb8, 1, 2, 3]);
        let record = headers.record().unwrap();
        assert!(record.windows(9).any(|bytes| bytes == &PROBE[4..13]));
        let next = headers.sample(&[0, 0, 1, 0x41, 0xe0, 1, 2, 3], [128, 128]).unwrap();
        assert!(!next.key);
        let mut changed = PROBE.to_vec();
        changed[7] += 1;
        assert!(headers.sample(&changed, [128, 128]).is_err());
    }

    #[test]
    fn reordering_requires_explicit_picture_order_and_accepts_a_b_slice() {
        let mut h = Headers::new(true);
        assert!(h.sample(PROBE, [128, 128]).is_err());
        let mut idr = PROBE.to_vec();
        // Replace POC mode 2 with mode 0 and a four-bit POC field.
        idr[9..13].copy_from_slice(&[0xe8, 0x20, 0x46, 0x40]);
        let mut h = Headers::new(true);
        assert!(h.sample(&idr, [128, 128]).unwrap().key);
        let b = h.sample(&[0, 0, 1, 0x01, 0xa8, 1, 2, 3], [128, 128]).unwrap();
        assert!(b.b && !b.key);
    }

    #[test]
    fn decline_wrong_geometry_depth_and_ambiguous_access_units() {
        let mut headers = Headers::default();
        assert!(headers.sample(PROBE, [128, 126]).is_err());
        let mut depth = PROBE.to_vec();
        depth[8] = 0xa4; // bit_depth_luma_minus8 starts with a zero
        assert!(Headers::default().sample(&depth, [128, 128]).is_err());
        headers.sample(PROBE, [128, 128]).unwrap();
        let p = [0, 0, 1, 0x41, 0xe0, 1, 2, 3];
        assert!(headers.sample(&p.repeat(2), [128, 128]).is_err());
        let b_slice = [0, 0, 1, 0x41, 0xa8, 1, 2, 3];
        assert!(headers.sample(&b_slice, [128, 128]).is_err());
    }
}
