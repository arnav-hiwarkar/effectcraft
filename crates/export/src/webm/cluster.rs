//! Forward-only WebM clusters. The sizing pass and the output pass build the same
//! per-packet layout from lengths. Only the latter touches the payload bytes.

use std::io::{self, Write};

use super::CLUSTER;
use crate::{ExportError, Result};

/// Borrow the existing VP9 frame or AV1 block, including interleaved Opus packets.
#[derive(Clone, Copy)]
pub(crate) struct Packet<'a> {
    pub ms: i64,
    pub track: u64,
    pub key: bool,
    pub prev_ms: Option<i64>,
    pub data: &'a [u8],
    pub alpha: Option<&'a [u8]>,
    /// Positive tail discard on the last Opus packet, in nanoseconds.
    pub discard_ns: u32,
}

fn too_large() -> ExportError {
    ExportError::Encode("WebM element exceeds the largest known EBML size".into())
}

const MAX_SIZE: u64 = (1 << 56) - 2;

pub(super) fn segment_size(len: u64) -> Result<[u8; 8]> {
    if len > MAX_SIZE {
        return Err(too_large());
    }
    Ok((len | (1 << 56)).to_be_bytes())
}

/// The all-ones value at every width is reserved for unknown sizes.
fn marked(n: u64) -> Result<u64> {
    if n > MAX_SIZE {
        return Err(too_large());
    }
    let width = (64 - (n + 1).leading_zeros()).div_ceil(7);
    Ok(n | (1 << (7 * width)))
}

fn significant(bytes: &[u8]) -> &[u8] {
    let first = bytes.iter().position(|&b| b != 0).unwrap_or_else(|| bytes.len().saturating_sub(1));
    &bytes[first..]
}

/// Keep the marked size so the byte count and the emitted header use the same width.
struct Element {
    id: u32,
    size: u64,
    total: u64,
}

impl Element {
    fn new(id: u32, body: u64) -> Result<Self> {
        let size = marked(body)?;
        let header = significant(&id.to_be_bytes()).len() + significant(&size.to_be_bytes()).len();
        // A validated body has at most 56 bits and the header at most 12 bytes.
        Ok(Self { id, size, total: body + header as u64 })
    }

    fn header(&self, dst: &mut impl Write) -> io::Result<()> {
        dst.write_all(significant(&self.id.to_be_bytes()))?;
        dst.write_all(significant(&self.size.to_be_bytes()))
    }
}

/// Coalesce adjacent headers before calling Out. The longest prefix is the
/// reference (10), additions (10), more (9), add ID (3) and additional (9).
fn prefix(out: &mut impl Write, fill: impl FnOnce(&mut &mut [u8]) -> io::Result<()>) -> Result<()> {
    let mut buf = [0; 48];
    let mut dst = &mut buf[..];
    fill(&mut dst).map_err(crate::io)?;
    let remaining = dst.len();
    out.write_all(&buf[..buf.len() - remaining]).map_err(crate::io)
}

struct AlphaGroup<'a> {
    outer: Element,
    reference: Option<i64>,
    additions: Element,
    more: Element,
    additional: Element,
    alpha: &'a [u8],
}

impl<'a> AlphaGroup<'a> {
    fn new(block: &Element, reference: Option<i64>, alpha: &'a [u8]) -> Result<Self> {
        let additional = Element::new(0xA5, alpha.len() as u64)?;
        // BlockAddID is always EE 81 01. Sparse video can need a signed reference wider than i16.
        let more = Element::new(0xA6, 3 + additional.total)?;
        let additions = Element::new(0x75A1, more.total)?;
        let reference_len = reference.map_or(0, |delta| if i16::try_from(delta).is_ok() { 4 } else { 10 });
        // Even two maximum-sized children plus the reference fit in u64.
        // Each parent must itself fit the smaller EBML limit.
        let outer = Element::new(0xA0, block.total + reference_len + additions.total)?;
        Ok(Self { outer, reference, additions, more, additional, alpha })
    }

    fn write_tail(&self, out: &mut impl Write) -> Result<()> {
        prefix(out, |dst| {
            if let Some(delta) = self.reference {
                if let Ok(short) = i16::try_from(delta) {
                    dst.write_all(&[0xFB, 0x82])?;
                    dst.write_all(&short.to_be_bytes())?;
                } else {
                    dst.write_all(&[0xFB, 0x88])?;
                    dst.write_all(&delta.to_be_bytes())?;
                }
            }
            self.additions.header(dst)?;
            self.more.header(dst)?;
            dst.write_all(&[0xEE, 0x81, 1])?;
            self.additional.header(dst)
        })?;
        out.write_all(self.alpha).map_err(crate::io)
    }
}

enum Group<'a> {
    Alpha(AlphaGroup<'a>),
    Tail { outer: Element, discard_ns: i32 },
}

impl Group<'_> {
    fn outer(&self) -> &Element {
        match self {
            Self::Alpha(group) => &group.outer,
            Self::Tail { outer, .. } => outer,
        }
    }

    fn write_tail(&self, out: &mut impl Write) -> Result<()> {
        match self {
            Self::Alpha(group) => group.write_tail(out),
            Self::Tail { discard_ns, .. } => prefix(out, |dst| {
                // DiscardPadding is signed. A fixed four-byte positive value
                // also keeps the size pass independent of the high bit.
                dst.write_all(&[0x75, 0xA2, 0x84])?;
                dst.write_all(&discard_ns.to_be_bytes())
            }),
        }
    }
}

struct Layout<'a> {
    track: u64,
    block: Element,
    group: Option<Group<'a>>,
}

impl<'a> Packet<'a> {
    fn layout(&self) -> Result<Layout<'a>> {
        let track = marked(self.track)?;
        let fields = significant(&track.to_be_bytes()).len() as u64 + 3;
        let body = fields.checked_add(self.data.len() as u64).ok_or_else(too_large)?;
        let block = Element::new(if self.alpha.is_some() || self.discard_ns != 0 { 0xA1 } else { 0xA3 }, body)?;
        let group = if self.discard_ns != 0 {
            if self.track != 2 || self.alpha.is_some() || self.discard_ns >= 20_000_000 {
                return Err(ExportError::Encode("Invalid WebM Opus tail discard".into()));
            }
            Some(Group::Tail { outer: Element::new(0xA0, block.total + 7)?, discard_ns: self.discard_ns as i32 })
        } else if let Some(alpha) = self.alpha {
            let reference = self.prev_ms.filter(|_| !self.key).map(|p| p.saturating_sub(self.ms).min(-1));
            Some(Group::Alpha(AlphaGroup::new(&block, reference, alpha)?))
        } else {
            None
        };
        Ok(Layout { track, block, group })
    }

    fn write(&self, out: &mut impl Write, base: i64) -> Result<()> {
        let layout = self.layout()?;
        let relative = self.ms.saturating_sub(base).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        prefix(out, |dst| {
            if let Some(group) = &layout.group {
                group.outer().header(dst)?;
            }
            layout.block.header(dst)?;
            dst.write_all(significant(&layout.track.to_be_bytes()))?;
            dst.write_all(&relative.to_be_bytes())?;
            dst.write_all(&[if self.key && layout.group.is_none() { 0x80 } else { 0 }])
        })?;
        out.write_all(self.data).map_err(crate::io)?;
        if let Some(group) = layout.group {
            group.write_tail(out)?;
        }
        Ok(())
    }
}

/// A render batch can exceed the signed 16-bit Block timecode range, even
/// with just one video frame and its interleaved Opus packets. Keep the fast
/// single-cluster route for ordinary batches. Split only after interleaving.
pub(crate) fn write_clusters<T>(out: &mut impl Write, seg_len: &mut u64, frames: &mut [T], packet: impl Fn(&T) -> Packet<'_>) -> Result<()> {
    let limit = i64::from(i16::MAX);
    let (min, max) = frames.iter().map(|f| packet(f).ms).fold((i64::MAX, i64::MIN), |(lo, hi), t| (lo.min(t), hi.max(t)));
    if max.saturating_sub(min) <= limit {
        return write_cluster(out, seg_len, frames, packet);
    }
    frames.sort_by_key(|f| {
        let p = packet(f);
        (p.ms, p.track)
    });
    let mut remaining = frames;
    let mut len = *seg_len;
    while let Some(first) = remaining.first() {
        let last = packet(first).ms.saturating_add(limit);
        let count = remaining.partition_point(|f| packet(f).ms <= last);
        let (group, rest) = remaining.split_at_mut(count);
        write_cluster(out, &mut len, group, &packet)?;
        remaining = rest;
    }
    *seg_len = len;
    Ok(())
}

/// Preserve insertion order for packets with identical track and timestamp.
/// Preflight the whole Segment before writing even the Cluster ID. A write
/// failure aborts the export through the caller's existing cleanup path.
fn write_cluster<T>(out: &mut impl Write, seg_len: &mut u64, frames: &mut [T], packet: impl Fn(&T) -> Packet<'_>) -> Result<()> {
    frames.sort_by_key(|frame| {
        let p = packet(frame);
        (p.ms, p.track)
    });
    let base = frames.first().map_or(0, |frame| packet(frame).ms);
    let timestamp = (base.max(0) as u64).to_be_bytes();
    let value = significant(&timestamp);
    let time = Element::new(0xE7, value.len() as u64)?;
    let mut body = time.total;
    for frame in frames.iter() {
        let layout = packet(frame).layout()?;
        let len = layout.group.map_or(layout.block.total, |group| group.outer().total);
        body = body.checked_add(len).ok_or_else(too_large)?;
    }
    let cluster = Element::new(CLUSTER, body)?;
    let next = seg_len.checked_add(cluster.total).ok_or_else(too_large)?;
    segment_size(next)?;

    prefix(out, |dst| {
        cluster.header(dst)?;
        time.header(dst)?;
        dst.write_all(value)
    })?;
    for frame in frames.iter() {
        packet(frame).write(out, base)?;
    }
    *seg_len = next;
    Ok(())
}

#[cfg(test)]
mod tests;
