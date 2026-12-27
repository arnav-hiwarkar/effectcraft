//! Cross-check the negotiated parameter sets and the slice headers they describe.
//! This validates picture boundaries and metadata, not the compressed slice data.

use std::collections::BTreeMap;
use std::sync::Arc;

use craft_media::bitstream::unescape_rbsp;
use craft_media::isobmff::{AvcConfig, HevcConfig};
use craft_video::{h264::decode as avc, hevc::decode as hevc};

use super::{HardwareRequest, next_nal, obu};

/// SliceQpY is visible without decoding residuals. This is deliberately
/// silent about macroblock QP, regional maps and native driver properties.
#[derive(Default)]
pub(super) struct Readback {
    bytes: u64,
    range: Option<(i32, i32)>,
    moved: Option<u64>,
    rate: super::b1::RateWindow,
}

impl Readback {
    pub(super) fn charge(&mut self, bytes: usize) -> Result<(), String> {
        self.bytes = self.bytes.checked_add(bytes as u64).ok_or("video sample size overflow")?;
        Ok(())
    }

    fn slice(&mut self, qp: i32) {
        let (min, max) = self.range.unwrap_or((qp, qp));
        self.range = Some((min.min(qp), max.max(qp)));
    }

    // Samples::one has validated the timing and parse has charged these
    // bytes to the checked total. This counts actual movie samples only.
    pub(super) fn delivery(&mut self, bytes: usize, cto: i32, reorder: i64, rate: [u32; 2]) {
        if reorder > 0 {
            // DTS starts at -reorder. A constant offset alone is no
            // evidence of reordering, and a moved sample need not be B.
            *self.moved.get_or_insert(0) += u64::from(i64::from(cto) != reorder * i64::from(rate[1]));
        }
        self.rate.window(bytes, rate);
    }

    pub(super) fn summary(&self, frames: u64, [num, den]: [u32; 2]) -> Option<String> {
        let duration = u128::from(frames) * u128::from(den);
        let bps = (u128::from(self.bytes) * 8 * u128::from(num)).checked_div(duration)?;
        let mut text = format!("observed {} video sample bytes over {frames} frames ({bps} bit/s average)", self.bytes);
        if let Some((peak, span)) = self.rate.peak() {
            text.push_str(&format!(", peak {peak} bit/s over sliding {span}-sample decode windows"));
        }
        if let Some(moved) = self.moved {
            text.push_str(&format!(", {moved} samples changed position between decode and presentation order"));
        }
        if let Some((min, max)) = self.range {
            text.push_str(&format!(", slice luma QP {min}..{max}"));
        }
        Some(text)
    }
}

pub(super) enum Headers {
    Avc {
        sps: Box<avc::params::Sps>,
        sets: BTreeMap<u32, avc::params::Pps>,
    },
    Hevc {
        sps: Arc<hevc::params::Sps>,
        sets: BTreeMap<u32, Arc<hevc::params::Pps>>,
    },
    /// The sequence header unit of the configuration.
    Av1 {
        sequence: Vec<u8>,
        geometry: obu::geometry::Geometry,
    },
}

// VUI code 2 leaves the value unspecified. The container supplies it in that case.
fn colour(r: &HardwareRequest, full: bool, codes: [u8; 3]) -> Result<(), String> {
    if full || codes.into_iter().zip([r.primaries, r.transfer, r.matrix]).any(|(got, wanted)| got != 2 && got != wanted) {
        return Err("the stream contradicts the requested colour or range".into());
    }
    Ok(())
}

fn parameter_set(nal: &[u8], kind: u8) -> Result<Vec<u8>, String> {
    let h = hevc::slice::NalHeader::parse(nal).map_err(|e| e.to_string())?;
    if h.nal_type != kind || h.layer_id != 0 || h.temporal_id != 0 {
        return Err("unexpected HEVC parameter set header".into());
    }
    Ok(unescape_rbsp(&nal[2..]))
}

// Accept ordinary alignment padding at the right and bottom only. Requiring a
// matching display size alone would allow unbounded padding in a tiny job.
fn geometry(r: &HardwareRequest, coded: (u32, u32), crop: (u32, u32, u32, u32), block: u32) -> Result<(), String> {
    if crop != (0, 0, r.width, r.height) || coded.0 > r.width.next_multiple_of(block) || coded.1 > r.height.next_multiple_of(block) {
        return Err("the coded dimensions or crop differ from the request".into());
    }
    Ok(())
}

/// Keep both codecs' parsed picture headers available to the B1 clock.
/// Only the negotiated codec's field can be populated.
#[derive(Default)]
pub(super) struct Slices {
    pub avc: Option<avc::slice::SliceHeader>,
    pub hevc: Option<hevc::slice::SliceHeader>,
}

// Both parsers consume the header from the front. A successful parse
// must also leave slice data in the unescaped prefix. For B1, avoid
// copying residuals from large slices just to read a short header.
// Retry from byte zero so an escape spanning the cut is handled once.
fn slice_header<T>(data: &[u8], b1: bool, parse: impl Fn(&[u8]) -> Result<T, String>) -> Result<T, String> {
    const SHORT: usize = 512;
    const LIMIT: usize = 256 * 1024;
    if b1 && data.len() > SHORT && let Ok(header) = parse(&unescape_rbsp(&data[..SHORT])) {
        return Ok(header);
    }
    parse(&unescape_rbsp(&data[..data.len().min(LIMIT)]))
}

impl Headers {
    pub(super) fn avc(c: &AvcConfig, sps: avc::params::Sps, r: &HardwareRequest) -> Result<Self, String> {
        if (c.profile, c.compatibility, c.level) != (sps.profile_idc, sps.constraint_flags, sps.level_idc) {
            return Err("avcC and its SPS disagree about the profile or level".into());
        }
        geometry(r, (sps.width(), sps.height()), sps.crop_rect(), 16)?;
        if let Some(v) = &sps.vui {
            colour(r, v.full_range, [v.colour_primaries, v.transfer_characteristics, v.matrix_coefficients])?;
        }
        let mut table = vec![None; 32];
        let index = sps.id as usize;
        *table.get_mut(index).ok_or("invalid H.264 SPS id")? = Some(sps);
        let mut sets = BTreeMap::new();
        for nal in &c.pps {
            let pps = avc::params::Pps::parse(&unescape_rbsp(&nal[1..]), &table).map_err(|e| e.to_string())?;
            if pps.num_slice_groups != 1 || sets.insert(pps.id, pps).is_some() {
                return Err("unsupported slice groups or duplicate H.264 PPS".into());
            }
        }
        let sps = table[index].take().ok_or("missing H.264 SPS")?;
        Ok(Self::Avc { sps: Box::new(sps), sets })
    }

    pub(super) fn hevc(c: &HevcConfig, nal: &[u8], r: &HardwareRequest) -> Result<Self, String> {
        let sps = hevc::params::Sps::parse(&parameter_set(nal, 33)?).map_err(|e| e.to_string())?;
        let p = &sps.ptl;
        if (c.general_profile_space, c.general_profile_idc, c.general_tier_flag, c.general_level_idc) != (p.profile_space, p.profile_idc, p.tier, p.level_idc)
            || (c.chroma_format_idc, c.bit_depth_luma, c.bit_depth_chroma) != (1, r.bit_depth, r.bit_depth)
            || p.interlaced_source
        {
            return Err("hvcC or the SPS contradicts the negotiated progressive Main stream".into());
        }
        geometry(r, (sps.width, sps.height), sps.crop_rect(), sps.ctb_size())?;
        if let Some(v) = &sps.vui {
            if v.field_seq {
                return Err("HEVC fields are not supported".into());
            }
            colour(r, v.full_range, [v.colour_primaries, v.transfer_characteristics, v.matrix_coefficients])?;
        }
        let vps = c.vps();
        let [vps] = vps.as_slice() else { return Err("only one HEVC VPS is supported".into()) };
        let vps = hevc::params::Vps::parse(&parameter_set(vps, 32)?).map_err(|e| e.to_string())?;
        if vps.id != sps.vps_id {
            return Err("the HEVC SPS names an unknown VPS".into());
        }
        let mut sets = BTreeMap::new();
        for nal in c.pps() {
            let pps = hevc::params::Pps::parse(&parameter_set(nal, 34)?).map_err(|e| e.to_string())?;
            if pps.sps_id != sps.id || sets.insert(pps.id, Arc::new(pps)).is_some() {
                return Err("unknown SPS or duplicate HEVC PPS".into());
            }
        }
        Ok(Self::Hevc { sps: Arc::new(sps), sets })
    }

    /// Called after the structural check has established one start and valid NAL lengths.
    pub(super) fn validate(&self, rest: &[u8], output: &mut Readback, cqp: Option<u8>) -> Result<(), String> {
        self.parse(rest, output, cqp, false).map(drop)
    }

    pub(super) fn parse(&self, rest: &[u8], output: &mut Readback, cqp: Option<u8>, keep_prior: bool) -> Result<Option<hevc::slice::SliceHeader>, String> {
        self.parse_slices(rest, output, cqp, keep_prior, false).map(|s| s.hevc)
    }

    pub(super) fn parse_b1(&self, rest: &[u8], output: &mut Readback, keep_prior: bool) -> Result<Slices, String> {
        self.parse_slices(rest, output, None, keep_prior, true)
    }

    pub(super) fn parse_slices(&self, mut rest: &[u8], output: &mut Readback, cqp: Option<u8>, keep_prior: bool, b1: bool) -> Result<Slices, String> {
        if cqp.is_some() && !matches!(self, Self::Hevc { .. }) {
            return Err("fixed luma QP requires HEVC".into());
        }
        output.charge(rest.len())?;
        if let Self::Av1 { sequence, geometry } = self {
            obu::validate(sequence, rest)?;
            return geometry.sample(rest).map(|()| Slices::default());
        }
        let mut avc_prev: Option<avc::slice::SliceHeader> = None;
        let mut hevc_prev: Option<hevc::slice::SliceHeader> = None;
        let mut last_segment = None;
        while !rest.is_empty() {
            let nal = next_nal(&mut rest).ok_or("broken NAL length")?;
            match self {
                Self::Av1 { .. } => {}
                Self::Avc { sps, sets } => {
                    let (&byte, data) = nal.split_first().ok_or("empty NAL unit")?;
                    let header = avc::slice::NalHeader::parse(byte).map_err(|e| e.to_string())?;
                    if !matches!(header.nal_unit_type, 1 | 5) {
                        continue;
                    }
                    if b1 && avc_prev.is_some() {
                        return Err("multiple slices in B1 trial".into());
                    }
                    let lookup = |id| sets.get(&id).map(|p| (p, sps.as_ref())).ok_or_else(|| avc::Error::MissingParameterSet(format!("PPS {id}")));
                    let (slice, pps, _) = slice_header(data, b1, |body| {
                        let parsed = avc::slice::SliceHeader::parse(body, header, lookup).map_err(|e| e.to_string())?;
                        if parsed.0.header_bits >= body.len() * 8 {
                            return Err("inconsistent or incomplete H.264 slices".into());
                        }
                        Ok(parsed)
                    })?;
                    if keep_prior && slice.no_output_of_prior_pics {
                        return Err("H.264 IDR discards pending pictures".into());
                    }
                    if slice.first_mb_in_slice >= sps.pic_width_in_mbs * sps.frame_height_in_mbs()
                        || (slice.idr && (slice.nal_ref_idc == 0 || !slice.slice_type.is_intra()))
                        || avc_prev.as_ref().map_or(slice.first_mb_in_slice != 0, |prev| {
                            slice.first_mb_in_slice <= prev.first_mb_in_slice || avc::slice::is_new_picture(prev, &slice, sps)
                        })
                    {
                        return Err("inconsistent or incomplete H.264 slices".into());
                    }
                    output.slice(slice.qp(pps));
                    avc_prev = Some(slice);
                }
                Self::Hevc { sps, sets } => {
                    let header = hevc::slice::NalHeader::parse(nal).map_err(|e| e.to_string())?;
                    if !header.is_vcl() {
                        continue;
                    }
                    // Count dependent segments too. They share an independent
                    // header but still add a second VCL to the access unit.
                    if b1 && last_segment.is_some() {
                        return Err("multiple slices in B1 trial".into());
                    }
                    let lookup =
                        |id| sets.get(&id).map(|p| (Arc::clone(p), Arc::clone(sps))).ok_or_else(|| hevc::Error::MissingParameterSet(format!("PPS {id}")));
                    let (slice, pps, _) = slice_header(&nal[2..], b1, |body| {
                        let parsed = hevc::slice::SliceHeader::parse(body, header, lookup, hevc_prev.as_ref()).map_err(|e| e.to_string())?;
                        if parsed.0.data_offset >= body.len() {
                            return Err("inconsistent or incomplete HEVC slices".into());
                        }
                        Ok(parsed)
                    })?;
                    if keep_prior && slice.no_output_of_prior_pics {
                        return Err("HEVC IDR discards pending pictures".into());
                    }
                    if !slice.pic_output
                        || (header.is_irap() && !slice.is_intra())
                        || last_segment.is_some_and(|address| slice.segment_address <= address)
                        || slice.first_slice_segment_in_pic != hevc_prev.is_none()
                        || hevc_prev.as_ref().is_some_and(|prev| prev.nal != header || prev.pps_id != slice.pps_id || prev.poc_lsb != slice.poc_lsb)
                    {
                        return Err("inconsistent or incomplete HEVC slices".into());
                    }
                    let qp = pps.init_qp.checked_add(slice.qp_delta).ok_or("invalid HEVC slice QP")?;
                    if let Some(wanted) = cqp {
                        // A matching slice base can conceal arbitrary local QP
                        // changes. Require the syntax to rule those out.
                        if pps.cu_qp_delta_enabled
                            || pps.transquant_bypass
                            || sps.pcm
                            || slice.dependent
                            || slice.is_b()
                            || slice.is_intra() != matches!(header.nal_type, 19 | 20)
                        {
                            return Err("cannot verify fixed luma QP for this HEVC stream".into());
                        }
                        if qp != i32::from(wanted) {
                            return Err(format!("HEVC slice luma QP {qp} differs from requested {wanted}"));
                        }
                    }
                    output.slice(qp);
                    // Only monotonically addressed segment layouts are supported here.
                    last_segment = Some(slice.segment_address);
                    if !slice.dependent {
                        hevc_prev = Some(slice);
                    }
                }
            }
        }
        Ok(Slices { avc: avc_prev, hevc: hevc_prev })
    }
}

#[cfg(test)]
mod tests {
    use super::Readback;

    #[test]
    fn movie_rate_uses_whole_sliding_windows_and_counts_actual_reordering() {
        let mut observed = Readback::default();
        let rate = [5, 2];
        for bytes in [100, 200] {
            observed.bytes += bytes as u64;
            observed.delivery(bytes, 2, 1, rate);
        }
        let short = observed.summary(2, rate).unwrap();
        assert!(!short.contains("peak"));
        assert!(short.contains("0 samples changed position"));
        // A P/B swap in the middle. The peak is the middle three
        // samples, excluding the small pictures on either side.
        for (bytes, cto) in [(300, 4), (400, 0), (100, 2)] {
            observed.bytes += bytes as u64;
            observed.delivery(bytes, cto, 1, rate);
        }
        let result = observed.summary(5, rate).unwrap();
        assert!(result.contains("2 samples changed position"));
        assert!(result.contains("peak 6000 bit/s"));
        assert!(result.contains("4400 bit/s average"));
    }
}
