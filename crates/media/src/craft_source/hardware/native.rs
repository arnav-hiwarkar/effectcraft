//! The compressed run as the native Mac decoder reads it, without a container.
//! Little-endian: `MAGIC`, eight `u32` (codec, bits, width, height, pictures,
//! skip, step, parameter sets), then each set and picture as a `u32` length and
//! its bytes. The reader is `helpers/videotoolbox/src/bin/effectcraft-decoder-videotoolbox/wire.rs`.
use craft_media::ByteSource;
use craft_media::isobmff::{CodecConfig, Mp4File};

use super::{Batch, Codec, Format, INPUT_LIMIT, MAX_FRAMES, Route, Track, Transfer, WINDOW_LIMIT};

const MAGIC: &[u8; 8] = b"ECVTDEC1";

// Mirrored in the helper's wire parser. Extended runs can only return
// a contiguous suffix of at most 16 pictures, even on a sequential scan.
const MAX_SEEK_INPUTS: usize = 512;
const MAX_SEEK_OUTPUTS: usize = 16;

impl Route {
    pub(super) fn native_jump(&self, target: usize) -> bool {
        !self.frames.is_empty() && (self.native_sparse() || target != self.first + self.frames.len()) && target + 1 != self.first
    }

    // A return across an IDR can alternate two full-capacity batches, even
    // when the requested pictures alone fit. Charge only the consecutive
    // used pictures touching the seam, and only on a demonstrated return.
    // Pass the original budget to replace_native so it can keep that edge.
    pub(super) fn native_slots(&self, track: &Track, target: usize, format: Format, room: usize, slots: usize) -> usize {
        let len = self.frames.len();
        let capacity = slots.min(room.min(4 * WINDOW_LIMIT) / format.bytes());
        if capacity < 2 || len == 0 || self.native_sparse() || self.native_jump(target) {
            return slots;
        }
        let reverse = target + 1 == self.first;
        let seam = if reverse { self.first } else { target };
        if !track.samples.get(seam).is_some_and(|sample| sample.is_sync) {
            return slots;
        }
        let Some(distance) = self.scrub.reuse_distance(target, 1) else { return slots };
        if distance >= capacity {
            return slots;
        }
        let touched = if reverse {
            self.used.trailing_ones()
        } else {
            (self.used << (u64::BITS as usize - len)).leading_ones()
        };
        capacity - distance.min(touched as usize)
    }

    pub(super) fn native_long_seek(&mut self, format: Format, track: &Track, target: usize, room: usize, slots: usize) -> Option<Batch> {
        let pool = self.ready.as_ref().is_some_and(|(_, install)| install.pool);
        self.native_window(format, track, target, room, slots, pool)
    }

    pub(super) fn native_window(&mut self, format: Format, track: &Track, target: usize, room: usize, slots: usize, pool: bool) -> Option<Batch> {
        let start = track.sync_sample_before(target);
        if !(MAX_FRAMES..MAX_SEEK_INPUTS).contains(&target.checked_sub(start)?) {
            return None;
        }
        let len = self.frames.len();
        let reverse = len != 0 && target + 1 == self.first;
        // Preserve a continuous scan across the 120th input.
        let consumed = len > 1 && self.used.count_ones() as usize == len;
        let sustained = consumed && ((reverse && self.descending) || (self.forward && target == self.first + len));
        // The extended wire requires dense output. For a proven small
        // forward step, cover just one more request and charge every
        // intervening frame. Never send a sparse step to this decoder.
        let isolated = pool && !reverse && self.native_jump(target);
        let stride = if isolated { self.native_stride(track, target).filter(|&step| step <= 4) } else { None };
        let (transfer, bytes) = if sustained || stride.is_some() {
            (Transfer::SequentialGop, 4 * WINDOW_LIMIT)
        } else {
            (Transfer::SingleGopSurface, WINDOW_LIMIT)
        };
        let available = if pool { self.native_slots(track, target, format, room, slots) } else { slots };
        let capacity = available.min(MAX_SEEK_OUTPUTS).min(room.min(bytes) / format.bytes());
        // A backwards step needs the same compressed prefix. Keep its
        // last pictures instead of speculatively reading past the request.
        let keep = if reverse || isolated { capacity.min(1 + stride.unwrap_or(0)) } else { capacity };
        let mut run = Batch::plan_bounded(format, track, target, room, keep, transfer, MAX_SEEK_INPUTS)?;
        if reverse {
            run.target = run.end.checked_sub(capacity)?.max(run.start);
            run.download = run.target;
        }
        if pool {
            return Some(self.replace_native(run, reverse, room, slots, stride.unwrap_or(1)));
        }
        self.clear();
        self.descending = reverse;
        Some(run)
    }
}

pub(super) fn input(batch: Batch, file: &Mp4File, source: &dyn ByteSource, index: usize) -> Option<Vec<u8>> {
    let sets: Vec<&[u8]> = match &file.tracks[index].entries.first()?.codec {
        CodecConfig::Avc(c) => c.sps.iter().chain(&c.pps).map(Vec::as_slice).collect(),
        CodecConfig::Hevc(c) => [c.vps(), c.sps(), c.pps()].concat(),
        _ => return None,
    };
    let mut out = header(batch, &sets)?;
    batch.samples(file, source, index, |data, _| unit(&mut out, data))?;
    (out.len() <= INPUT_LIMIT + (1 << 20)).then_some(out)
}

fn header(batch: Batch, sets: &[&[u8]]) -> Option<Vec<u8>> {
    let format = batch.format;
    let codec = match format.codec {
        Codec::Avc => 0,
        Codec::Hevc => 1,
    };
    let mut out = MAGIC.to_vec();
    let counts = [batch.end - batch.start, batch.download - batch.start, batch.step, sets.len()];
    for value in [codec, if format.ten { 10 } else { 8 }, format.width, format.height] {
        out.extend(value.to_le_bytes());
    }
    for value in counts {
        out.extend(u32::try_from(value).ok()?.to_le_bytes());
    }
    for set in sets {
        unit(&mut out, set)?;
    }
    Some(out)
}

fn unit(out: &mut Vec<u8>, bytes: &[u8]) -> Option<()> {
    out.extend(u32::try_from(bytes.len()).ok()?.to_le_bytes());
    out.extend_from_slice(bytes);
    Some(())
}

#[cfg(test)]
mod tests {
    use super::{Batch, Codec, header, unit};
    use crate::craft_source::hardware::Format;

    /// The same bytes as `EXAMPLE` in the decoder's `wire.rs`: HEVC Main10, 4x2, two pictures of
    /// which the second is wanted.
    const EXAMPLE: &[u8] = b"ECVTDEC1\
        \x01\0\0\0\x0a\0\0\0\x04\0\0\0\x02\0\0\0\x02\0\0\0\x01\0\0\0\x01\0\0\0\x03\0\0\0\
        \x01\0\0\0v\x02\0\0\0ss\x01\0\0\0p\
        \x03\0\0\0idr\x01\0\0\0n";

    #[test]
    fn writes_what_the_native_decoder_reads() {
        let format = Format { width: 4, height: 2, codec: Codec::Hevc, ten: true };
        let batch = Batch { format, start: 3, download: 4, target: 4, end: 5, step: 1 };
        let mut out = header(batch, &[&b"v"[..], b"ss", b"p"]).unwrap();
        unit(&mut out, b"idr").unwrap();
        unit(&mut out, b"n").unwrap();
        assert_eq!(out, EXAMPLE);
    }
}
