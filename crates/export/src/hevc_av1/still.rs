//! A fixed point of the pinned, single-reference HEVC encoder. A shared
//! source only earns a probe. A P picture must reproduce its entire filtered
//! reference before its slice data can be used on the next identical input.

use std::sync::{Arc, Weak};

use craft_media::bitstream::unescape_rbsp;
use craft_video::hevc::{Encoder, RateControl, decode::params};
use effectcraft_raster::yuv::{Frame420, Planes};
use effectcraft_render::memory::MemoryHolder;

use super::{ExportError, Packet, Pixels, Region, Result, enc_err, encode_hevc};
use crate::reuse::Reservation;

/// A weak owner prevents address recycling without holding the sample storage.
/// Repacking identical pixels in a different allocation just misses.
pub(super) enum Source {
    Packed(Weak<Frame420>),
    Deep(Weak<Planes<u16>>),
    Serial(Weak<Pixels>),
}

impl Source {
    pub(super) fn new(pixels: &Pixels, serial: Option<&Arc<Pixels>>) -> Option<Self> {
        match pixels {
            Pixels::Held420(p) => Some(Self::Packed(Arc::downgrade(p))),
            Pixels::Hevc10(p) => Some(Self::Deep(Arc::downgrade(p))),
            Pixels::Yuv420(..) => serial.filter(|p| std::ptr::eq(Arc::as_ptr(*p), pixels)).map(|p| Self::Serial(Arc::downgrade(p))),
            _ => None,
        }
    }

    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Packed(a), Self::Packed(b)) => a.ptr_eq(b),
            (Self::Deep(a), Self::Deep(b)) => a.ptr_eq(b),
            (Self::Serial(a), Self::Serial(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

struct Stable {
    packet: Packet,
    _reservation: Arc<dyn MemoryHolder>,
}

pub(super) struct Still {
    // Both counts are local to this lane, excluding complete group replays.
    shown: u32,
    coded: u32,
    previous: Option<Source>,
    stable: Option<Stable>,
    budget: Option<usize>,
}

impl Still {
    pub(super) fn new(enc: &Encoder, budget: Option<usize>) -> Option<Self> {
        let cfg = enc.config();
        if !matches!(cfg.rate, RateControl::ConstantQp(_)) || !(3..=256).contains(&cfg.keyint) {
            return None;
        }
        let [_, sps, pps] = enc.parameter_sets();
        let s = params::Sps::parse(&unescape_rbsp(sps.get(2..)?)).ok()?;
        let p = params::Pps::parse(&unescape_rbsp(pps.get(2..)?)).ok()?;
        let [refs] = s.st_rps.as_slice() else { return None };
        // last_reconstruction() is cropped. Never infer equality of hidden
        // padding. Only the preceding filtered samples can affect prediction.
        if (s.width, s.height) != (cfg.width, cfg.height)
            || s.conf_win != (0, 0, 0, 0)
            || s.log2_max_poc_lsb != 8
            || s.max_num_reorder != 0
            || s.temporal_mvp
            || s.long_term_refs_present
            || s.sao
            || refs.s0.as_slice() != [(-1, true)]
            || !refs.s1.is_empty()
            || p.id != 0
            || p.sps_id != s.id
            || p.num_extra_slice_header_bits != 0
            || p.output_flag_present
            || p.num_ref_idx_l0_default != 1
            || p.tiles_enabled
            || p.entropy_coding_sync
            || p.cu_qp_delta_enabled
        {
            return None;
        }
        Some(Self { shown: 0, coded: 0, previous: None, stable: None, budget })
    }

    fn repeated(&self, source: Option<&Source>) -> bool {
        self.shown != 0 && self.previous.as_ref().zip(source).is_some_and(|(a, b)| a.same(b))
    }

    /// With no group cache to populate we can return before widening. Only
    /// the same allocation as the already validated and encoded source fits.
    pub(super) fn replay(&mut self, source: Option<&Source>, keyint: u32) -> Result<Option<Packet>> {
        if self.shown >= keyint || !self.repeated(source) {
            return Ok(None);
        }
        let Some(stable) = &mut self.stable else { return Ok(None) };
        retime(&mut stable.packet, self.shown - 1, self.shown)?;
        log::debug!(target: "effectcraft_export", "HEVC fixed reference replay poc={}", self.shown);
        self.shown += 1;
        Ok(Some(stable.packet.clone()))
    }

    fn begin(&mut self, enc: &mut Encoder, source: Option<Source>) -> Result<bool> {
        if self.shown == enc.config().keyint {
            // The physical encoder no longer knows the logical IDR position.
            // A fresh CQ encoder starts with the same parameter sets and IDR.
            if self.shown != self.coded {
                *enc = Encoder::new(enc.config().clone()).map_err(enc_err)?;
            }
            self.shown = 0;
            self.coded = 0;
        }
        let repeat = self.repeated(source.as_ref());
        self.previous = source;
        self.stable = None;
        Ok(repeat)
    }

    fn encode(&mut self, enc: &mut Encoder, p: &Planes<u16>, regions: &[Region], source: Option<Source>) -> Result<Packet> {
        if let Some(packet) = self.replay(source.as_ref(), enc.config().keyint)? {
            return Ok(packet);
        }
        let repeat = self.begin(enc, source)?;
        let before = if repeat { snapshot(enc, self.budget) } else { None };
        let width = enc.config().width as usize;
        let mut packet = encode_hevc(p, enc, width, regions)?;
        if self.coded != self.shown {
            // Motion resumed. The codec still has the exact reference, but
            // its POC trails the display clock until the next IDR.
            retime(&mut packet, self.coded, self.shown)?;
        }
        if let Some((reference, grant)) = before
            && enc.last_reconstruction() == Some(&reference)
            && has_poc(&packet, self.shown)
            && packet.data.len() <= 1 << 20
        {
            drop(reference);
            drop(grant);
            if let Some(reservation) = Reservation::admit(packet.data.len(), self.budget) {
                self.stable = Some(Stable { packet: packet.clone(), _reservation: reservation });
            }
        }
        self.shown += 1;
        self.coded += 1;
        Ok(packet)
    }
}

/// Repairs advance the same logical clock, but never earn a hold.
pub(super) fn submit(
    state: Option<&mut Still>,
    enc: &mut Encoder,
    p: &Planes<u16>,
    regions: &[Region],
    source: Option<Source>,
    adjacent: bool,
) -> Result<Packet> {
    let Some(state) = state else {
        let width = enc.config().width as usize;
        return encode_hevc(p, enc, width, regions);
    };
    if !adjacent {
        state.previous = None;
    }
    state.encode(enc, p, regions, source)
}

fn snapshot(enc: &Encoder, budget: Option<usize>) -> Option<([Vec<u16>; 3], Arc<dyn MemoryHolder>)> {
    let cfg = enc.config();
    let bytes = (cfg.width as usize).checked_mul(cfg.height as usize)?.checked_mul(3)?;
    if bytes > 32 << 20 {
        return None;
    }
    let grant = Reservation::admit(bytes, budget)?;
    Some((enc.last_reconstruction()?.clone(), grant))
}

// One length-prefixed TRAIL_R. The first two RBSP bytes contain first_slice=1,
// PPS 0, slice_type P (010), eight POC bits, SPS RPS=1, no active override,
// and five_minus_max_num_merge_cand=0 (1). Neither byte can be zero, so
// replacing these bits cannot add or remove an emulation prevention byte.
fn has_poc(packet: &Packet, poc: u32) -> bool {
    let Some((len, nal)) = packet.data.split_first_chunk::<4>() else { return false };
    let [2, 1, a, b, _, ..] = nal else { return false };
    !packet.key
        && packet.cto == 0
        && u32::from_be_bytes(*len) as usize == nal.len()
        && u32::from(u16::from_be_bytes([*a, *b])) == (0xd005 | (poc << 3))
}

fn retime(packet: &mut Packet, from: u32, to: u32) -> Result<()> {
    if !has_poc(packet, from) || to > 255 {
        return Err(ExportError::Encode("HEVC fixed-reference picture order changed unexpectedly".into()));
    }
    packet.data[6..8].copy_from_slice(&(0xd005 | ((to as u16) << 3)).to_be_bytes());
    Ok(())
}
