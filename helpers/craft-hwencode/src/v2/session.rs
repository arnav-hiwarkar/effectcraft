use serde::{Deserialize, Serialize};

use super::{Chroma, Opened, Plan, ProbeRequest, ProbeResponse, Refusal};

/// Safe boundary shared by the helper and an in-process harness. No thread
/// bounds are implied. A vendor session can be bound to its opening thread.
pub trait HwEncode {
    type Session: EncodeSession;

    /// Transport failures (including a crashed probe) have no reply.
    fn probe(&self, request: &ProbeRequest) -> Result<ProbeResponse, Refusal>;
    fn open(&self, plan: &Plan) -> Result<(Opened, Self::Session), Refusal>;
}

pub trait EncodeSession {
    /// A returned credit releases the borrowed input. An encoder retaining
    /// pictures past submit must first copy them into its own bounded pool.
    fn submit(&mut self, slot: Slot<'_>) -> Result<Credits, Refusal>;
    fn poll(&mut self) -> Result<Vec<Packet>, Refusal>;
    fn flush(&mut self) -> Result<Vec<Packet>, Refusal>;
    fn cancel(&mut self);
    /// Only a drained or cancelled session closes normally. Drop must also
    /// release resources on early return, without publishing any output.
    fn close(self) -> Result<(), Refusal>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Credits {
    pub token: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Packet {
    pub pts: i64,
    pub dts: i64,
    pub key: bool,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PixelFormat {
    Nv12,
    P010,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plane {
    /// Byte offset relative to the start of the input slot.
    pub offset: u64,
    pub stride: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    pub format: PixelFormat,
    pub y: Plane,
    pub uv: Plane,
}

#[derive(Clone, Copy, Debug)]
pub struct Slot<'a> {
    pub token: u64,
    pub frame: u64,
    pub layout: Layout,
    pub bytes: &'a [u8],
}

const MAX_BYTES: u64 = 256 * 1024 * 1024;

impl Layout {
    /// Build the tight layout and its byte budget before allocating anything.
    pub fn packed(plan: &Plan) -> Result<(Self, usize), Refusal> {
        if plan.alpha {
            return Err(Refusal::AlphaUnsupported);
        }
        if plan.chroma != Chroma::Yuv420 {
            return Err(Refusal::ChromaUnsupported);
        }
        if plan.width == 0 || plan.height == 0 || !plan.width.is_multiple_of(2) || !plan.height.is_multiple_of(2) {
            return Err(Refusal::ResolutionUnsupported);
        }
        let (format, bytes_per_sample) = match plan.depth {
            8 => (PixelFormat::Nv12, 1),
            10 => (PixelFormat::P010, 2),
            _ => return Err(Refusal::BitDepthUnsupported),
        };
        let stride = u64::from(plan.width) * bytes_per_sample;
        let offset = stride.checked_mul(u64::from(plan.height)).ok_or(Refusal::InvalidSlot)?;
        let size = offset.checked_add(offset / 2).filter(|&n| n <= MAX_BYTES).ok_or(Refusal::InvalidSlot)?;
        let layout = Self { format, y: Plane { offset: 0, stride }, uv: Plane { offset, stride } };
        Ok((layout, usize::try_from(size).map_err(|_| Refusal::InvalidSlot)?))
    }
}

impl<'a> Slot<'a> {
    /// Validate explicit byte strides, padding and non-overlap before slicing.
    pub fn planes(&self, plan: &Plan) -> Result<(&'a [u8], &'a [u8]), Refusal> {
        let (tight, _) = Layout::packed(plan)?;
        let Layout { format, y, uv } = self.layout;
        if tight.format != format || self.bytes.len() as u64 > MAX_BYTES {
            return Err(Refusal::InvalidSlot);
        }
        let bytes = self.bytes;
        let plane = |p: Plane, rows: u32| -> Result<(u64, &'a [u8]), Refusal> {
            if p.stride < tight.y.stride || (format == PixelFormat::P010 && (!p.stride.is_multiple_of(2) || !p.offset.is_multiple_of(2))) {
                return Err(Refusal::InvalidSlot);
            }
            let len = p.stride.checked_mul(u64::from(rows)).ok_or(Refusal::InvalidSlot)?;
            let end = p.offset.checked_add(len).ok_or(Refusal::InvalidSlot)?;
            if end > self.bytes.len() as u64 {
                return Err(Refusal::InvalidSlot);
            }
            Ok((end, &bytes[p.offset as usize..end as usize]))
        };
        let (y_end, luma) = plane(y, plan.height)?;
        let (uv_end, chroma) = plane(uv, plan.height / 2)?;
        if y.offset < uv_end && uv.offset < y_end {
            return Err(Refusal::InvalidSlot);
        }
        Ok((luma, chroma))
    }
}
