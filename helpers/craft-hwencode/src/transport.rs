//! Two transports share the Encoder interface. In-process calls can borrow
//! input directly. A helper must retain surfaces or shared slots until ack.
use crate::{ActualSettings, AdapterKey, Chroma, Encoder, Packet, Plan, Refusal};
use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotLease {
    pub slot: usize,
    pub generation: u64,
}

#[derive(Default, Debug)]
struct Slot {
    generation: u64,
    busy: bool,
}

/// Credit bookkeeping only. A lease stays live until the encoder acknowledges
/// that it has stopped reading the slot. Sending the frame is insufficient.
#[derive(Debug)]
pub struct ShmRing {
    slots: Vec<Slot>,
    total_bytes: usize,
}

impl ShmRing {
    pub fn new(slots: usize, slot_bytes: usize, max_total_bytes: usize) -> Result<Self, Refusal> {
        let total_bytes = slots.checked_mul(slot_bytes).ok_or(Refusal::InvalidSlot)?;
        if !(1..=8).contains(&slots) || slot_bytes == 0 || total_bytes > max_total_bytes || max_total_bytes > MAX_BYTES {
            return Err(Refusal::InvalidSlot);
        }
        Ok(Self { slots: (0..slots).map(|_| Slot::default()).collect(), total_bytes })
    }

    pub fn acquire(&mut self) -> Option<SlotLease> {
        let (slot, s) = self.slots.iter_mut().enumerate().find(|(_, s)| !s.busy && s.generation < u64::MAX)?;
        s.generation = s.generation.checked_add(1)?;
        s.busy = true;
        Some(SlotLease { slot, generation: s.generation })
    }

    /// Release only in response to the matching encoder acknowledgement.
    pub fn release(&mut self, lease: SlotLease) -> Result<(), Refusal> {
        let s = self.slots.get_mut(lease.slot).ok_or(Refusal::InvalidSlot)?;
        if !s.busy || s.generation != lease.generation {
            return Err(Refusal::InvalidSlot);
        }
        s.busy = false;
        Ok(())
    }

    pub fn in_flight(&self) -> usize {
        self.slots.iter().filter(|s| s.busy).count()
    }
    pub fn free_slots(&self) -> usize {
        self.slots.iter().filter(|s| !s.busy && s.generation < u64::MAX).count()
    }
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceFormat {
    Nv12,
    P010,
    Bgra,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfacePool {
    pub adapter: AdapterKey,
    pub format: SurfaceFormat,
    pub width: u32,
    pub height: u32,
    pub count: u32,
    pub bytes_per_surface: u64,
}

impl SurfacePool {
    /// Permit pitch padding but reject even a single undersized surface.
    pub fn validate(&self, plan: &Plan) -> Result<(), Refusal> {
        use Refusal::SurfaceImportFailed;
        if self.adapter != plan.adapter || self.adapter.0.is_empty() {
            return Err(Refusal::AdapterMismatch);
        }
        if !(1..=16).contains(&self.count)
            || self.width == 0
            || self.height == 0
            || (self.width, self.height) != (plan.width, plan.height)
            || (plan.chroma == Chroma::Yuv420 && (!self.width.is_multiple_of(2) || !self.height.is_multiple_of(2)))
        {
            return Err(SurfaceImportFailed);
        }
        let pixels = u64::from(self.width) * u64::from(self.height);
        let minimum = match (self.format, plan.alpha, plan.chroma, plan.depth) {
            (SurfaceFormat::Bgra, true, _, _) | (SurfaceFormat::Bgra, _, Chroma::Rgb, _) => pixels.checked_mul(4),
            (SurfaceFormat::Nv12, false, Chroma::Yuv420, 8) => pixels.checked_add(pixels / 2),
            (SurfaceFormat::P010, false, Chroma::Yuv420, 10) => pixels.checked_mul(3),
            _ => None,
        }
        .ok_or(SurfaceImportFailed)?;
        let total = self.bytes_per_surface.checked_mul(u64::from(self.count)).ok_or(SurfaceImportFailed)?;
        if self.bytes_per_surface < minimum || total > MAX_BYTES as u64 {
            return Err(SurfaceImportFailed);
        }
        Ok(())
    }
}

/// No staging copy at this boundary.
pub struct InProcessTransport<E: Encoder> {
    encoder: E,
}

impl<E: Encoder> InProcessTransport<E> {
    pub fn new(encoder: E) -> Self {
        Self { encoder }
    }
    pub fn name(&self) -> &'static str {
        "in-process"
    }
}

impl<E: Encoder> Encoder for InProcessTransport<E> {
    fn open(&mut self, plan: &Plan) -> Result<ActualSettings, Refusal> {
        self.encoder.open(plan)
    }
    fn submit(&mut self, frame: &[u8]) -> Result<Vec<Packet>, Refusal> {
        self.encoder.submit(frame)
    }
    fn flush(&mut self) -> Result<Vec<Packet>, Refusal> {
        self.encoder.flush()
    }
    fn cancel(&mut self) {
        self.encoder.cancel();
    }
}

/// Marker for the same backend in the installed helper. The launcher must
/// resolve the path relative to the trusted application installation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelperTransport {
    pub helper_path: String,
    pub protocol_version: u32,
}

impl HelperTransport {
    pub fn validate(&self) -> Result<(), Refusal> {
        if self.helper_path.trim().is_empty() {
            return Err(Refusal::HelperMissing);
        }
        if !(1..=2).contains(&self.protocol_version) {
            return Err(Refusal::VersionMismatch);
        }
        Ok(())
    }
}
