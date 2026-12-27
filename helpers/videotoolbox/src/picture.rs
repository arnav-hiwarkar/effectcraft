//! Wire pictures are tight planar Y/U/V or biplanar Y/UV. CoreVideo has two
//! independently pitched planes, with high-aligned codes for video-range x420.
use crate::rate::{VtCodec, VtConfig};
use serde_json::{Value, json};
use std::io::{self, IoSliceMut, Read, Seek, SeekFrom};

pub enum Input<'a> {
    /// A disposable configuration picture, generated in the locked buffer.
    Grey,
    /// Tight Y, U, V in the exchange slot. Main10 codes are low aligned.
    Planar(&'a mut dyn Read),
    /// Positioned at the first active byte. Consume Y and then UV under the buffer lock.
    Surface(&'a mut dyn Read),
    Repeat,
}

/// Payload written at each step of a successful import. A byte copied
/// into scratch and then interleaved appears in two separate columns.
#[derive(Default)]
pub struct Import {
    slot: u64,
    scratch: u64,
    repacked: u64,
}

impl Import {
    pub fn add(&mut self, part: Self) {
        self.slot = self.slot.saturating_add(part.slot);
        self.scratch = self.scratch.saturating_add(part.scratch);
        self.repacked = self.repacked.saturating_add(part.repacked);
    }

    pub fn receipt(&self, fill: std::time::Duration) -> Value {
        json!({
            "slot_bytes": self.slot, "scratch_bytes": self.scratch, "repacked_bytes": self.repacked,
            "fill_ns": u64::try_from(fill.as_nanos()).unwrap_or(u64::MAX)
        })
    }
}

#[derive(Clone, Copy)]
pub struct Picture {
    width: usize,
    height: usize,
    ten_bit: bool,
}

impl From<VtConfig> for Picture {
    fn from(config: VtConfig) -> Self {
        // VtConfig bounds both even dimensions by MAX_SIDE (8192).
        Self { width: config.width as usize, height: config.height as usize, ten_bit: config.codec == VtCodec::HevcMain10 }
    }
}

impl Picture {
    fn row_bytes(self) -> usize {
        self.width * if self.ten_bit { 2 } else { 1 }
    }

    pub fn wire_bytes(self) -> usize {
        self.row_bytes() * self.height * 3 / 2
    }

    pub fn surface_format(self) -> &'static str {
        if self.ten_bit { "p010le" } else { "nv12" }
    }

    pub fn input<'a>(self, request: &Value, offset: u64, file: &'a mut (impl Read + Seek), surface_offered: bool) -> Result<Input<'a>, String> {
        match request["op"].as_str() {
            // VT never negotiates patches. A retained input can still be
            // referenced by the encoder, even across a keyframe boundary.
            Some("encode.surface_patch") => Err("VideoToolbox does not accept surface patches".into()),
            Some("encode.repeat_surface") => {
                let frame = request["frame"].as_u64().ok_or("missing frame")?;
                let previous = request["previous"].as_u64().ok_or("missing predecessor")?;
                if !surface_offered || previous.checked_add(1) != Some(frame) {
                    return Err("invalid surface predecessor".into());
                }
                for key in request.as_object().ok_or("expected a repeat request")?.keys() {
                    if !matches!(key.as_str(), "op" | "job" | "frame" | "slot" | "previous") {
                        return Err(format!("unexpected repeat field {key}"));
                    }
                }
                Ok(Input::Repeat)
            }
            Some("encode.surface") => {
                if !surface_offered || request["layout"] != self.surface_format() {
                    return Err("surface layout was not negotiated for this job".into());
                }
                // All geometry and colour come from open. Never accept a second
                // description of the slot or override the negotiated interpretation.
                for key in request.as_object().ok_or("expected a surface request")?.keys() {
                    if !matches!(key.as_str(), "op" | "job" | "frame" | "slot" | "layout") {
                        return Err(format!("unexpected surface field {key}"));
                    }
                }
                self.seek_slot(file, offset)?;
                Ok(Input::Surface(file))
            }
            Some("encode.frame") => {
                // Spatial AQ on the session does not authorize picture maps.
                for key in request.as_object().ok_or("expected a planar request")?.keys() {
                    if !matches!(key.as_str(), "op" | "job" | "frame" | "slot" | "planes") {
                        return Err(format!("unexpected planar field {key}"));
                    }
                }
                self.validate_planes(&request["planes"], offset)?;
                self.seek_slot(file, offset)?;
                Ok(Input::Planar(file))
            }
            _ => Err("expected a picture request".into()),
        }
    }

    // A surface has no plane descriptors to check its final offset.
    // Both fresh inputs need the cursor at the exact start before a
    // borrow can be handed to the independently pitched plane readers.
    fn seek_slot(self, file: &mut impl Seek, offset: u64) -> Result<(), String> {
        offset.checked_add(self.wire_bytes() as u64).ok_or("input slot offset overflow")?;
        if file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())? != offset {
            return Err("unexpected input slot position".into());
        }
        Ok(())
    }

    // The protocol gives sizes in samples, strides and lengths in bytes.
    // Validate every field before reading any part of the slot.
    pub fn validate_planes(self, planes: &Value, offset: u64) -> Result<(), String> {
        let planes = planes.as_array().filter(|p| p.len() == 3).ok_or("expected Y, U, V planes")?;
        let mut at = offset;
        for (i, plane) in planes.iter().enumerate() {
            let scale = if i == 0 { 1 } else { 2 };
            let (w, h) = (self.width / scale, self.height / scale);
            let stride = self.row_bytes() / scale;
            let len = (stride * h) as u64;
            let size_matches = matches!(
                plane["size"].as_array().map(Vec::as_slice),
                Some([width, height]) if width.as_u64() == Some(w as u64) && height.as_u64() == Some(h as u64)
            );
            if plane.as_object().is_none_or(|fields| fields.len() != 4)
                || plane["offset"].as_u64() != Some(at)
                || !size_matches
                || plane["stride"].as_u64() != Some(stride as u64)
                || plane["len"].as_u64() != Some(len)
            {
                return Err(format!("expected plane {i} at byte {at}, {w}x{h} with {stride} bytes per row"));
            }
            at = at.checked_add(len).ok_or("input plane offset overflow")?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn grey(self) -> Vec<u8> {
        let y_end = self.row_bytes() * self.height;
        let mut data = vec![0; self.wire_bytes()];
        if self.ten_bit {
            let (y, uv) = data.split_at_mut(y_end);
            for (plane, code) in [(y, 504u16), (uv, 512u16)] {
                for word in plane.chunks_exact_mut(2) {
                    word.copy_from_slice(&code.to_le_bytes());
                }
            }
        } else {
            data[..y_end].fill(126);
            data[y_end..].fill(128);
        }
        data
    }

    /// Bound the slice made from the plane pointer at the last active byte.
    /// Pitch describes the distance between rows, including on a cropped mapping.
    pub fn span(self, index: usize, width: usize, height: usize, stride: usize) -> Result<usize, String> {
        let scale = match index {
            0 => 1,
            1 => 2,
            _ => return Err("unexpected CoreVideo plane".into()),
        };
        if width != self.width / scale || height != self.height / scale {
            return Err(format!("unexpected CoreVideo plane {index} geometry"));
        }
        self.plane_extents(index, stride).map(|(active, _)| active)
    }

    fn plane_extents(self, index: usize, stride: usize) -> Result<(usize, usize), String> {
        if index > 1 || stride < self.row_bytes() || (self.ten_bit && !stride.is_multiple_of(2)) {
            return Err(format!("unexpected CoreVideo plane {index} or byte stride"));
        }
        let rows = if index == 0 { self.height } else { self.height / 2 };
        let full = stride.checked_mul(rows).filter(|&n| n <= isize::MAX as usize && n != 0).ok_or("CoreVideo plane size overflow")?;
        Ok((full - (stride - self.row_bytes()), full))
    }

    #[cfg(test)]
    fn plane_bytes(self, index: usize, stride: usize) -> Result<usize, String> {
        self.plane_extents(index, stride).map(|(_, full)| full)
    }

    pub fn fill_plane(self, index: usize, stride: usize, dst: &mut [u8], input: &mut Input<'_>) -> Result<Import, String> {
        let (active, full) = self.plane_extents(index, stride)?;
        if dst.len() != active && dst.len() != full {
            return Err("incorrect destination plane length".into());
        }
        let dst = &mut dst[..active];
        let row = self.row_bytes();
        let mut copied = Import::default();
        let reader = match input {
            Input::Grey => {
                // The original planar probe uses 126/128 at eight bits and
                // 504/512 at ten. Both give the same high byte in P010LE.
                let code = if index == 0 { 126 } else { 128 };
                for line in dst.chunks_mut(stride) {
                    if self.ten_bit {
                        line[..row].as_chunks_mut::<2>().0.fill([0, code]);
                    } else {
                        line[..row].fill(code);
                    }
                }
                return Ok(copied);
            }
            Input::Planar(reader) => return self.read_planar(*reader, index, stride, dst),
            Input::Surface(reader) => reader,
            Input::Repeat => return Err("cannot write a retained surface".into()),
        };
        let failed = |e| format!("cannot read surface plane {index}: {e}");
        if !self.ten_bit {
            copied.slot = read_rows(*reader, dst, stride, 0..row).map_err(failed)?;
            return Ok(copied);
        }
        let validate = |words: &mut [u8]| {
            if p010_aligned(words) {
                Ok(())
            } else {
                Err(format!("expected high-aligned P010LE samples in plane {index}"))
            }
        };
        for band in main10_bands(dst, stride, row) {
            if stride == row {
                read_tight_main10(*reader, band, failed, validate)?;
                copied.slot += band.len() as u64;
            } else {
                copied.slot += read_rows(*reader, band, stride, 0..row).map_err(failed)?;
                for line in band.chunks_mut(stride) {
                    validate(&mut line[..row])?;
                }
            }
        }
        Ok(copied)
    }

    // The mapping is already checked and exclusively locked. Place U in
    // the first half of every active chroma row, then V in the second.
    // Neither the wire layout nor the mapping needs a second picture.
    fn read_planar(self, reader: &mut dyn Read, index: usize, stride: usize, dst: &mut [u8]) -> Result<Import, String> {
        let row = self.row_bytes();
        let mut copied = Import::default();
        if index == 0 {
            let failed = |e| format!("cannot read Y: {e}");
            if !self.ten_bit {
                copied.slot = read_rows(reader, dst, stride, 0..row).map_err(failed)?;
                return Ok(copied);
            }
            for band in main10_bands(dst, stride, row) {
                if stride == row {
                    read_tight_main10(reader, band, failed, align_luma)?;
                    copied.slot += band.len() as u64;
                    copied.repacked += band.len() as u64;
                    continue;
                }
                copied.slot += read_rows(reader, band, stride, 0..row).map_err(failed)?;
                for line in band.chunks_mut(stride) {
                    align_luma(&mut line[..row])?;
                    copied.repacked += row as u64;
                }
            }
            return Ok(copied);
        }

        let half = row / 2;
        copied.slot += read_rows(reader, dst, stride, 0..half).map_err(|e| format!("cannot read U: {e}"))?;
        // U precedes all of V on the wire. Once a V batch arrives both
        // halves are local to these rows and no later read can touch them.
        let mut scratch = Vec::with_capacity(row);
        for band in dst.chunks_mut(stride.saturating_mul(PITCHED_ROWS)) {
            copied.slot += read_rows(reader, band, stride, half..row).map_err(|e| format!("cannot read V: {e}"))?;
            for line in band.chunks_mut(stride) {
                let active = &mut line[..row];
                scratch.clear();
                scratch.extend_from_slice(active);
                copied.scratch += scratch.len() as u64;
                let (cb, cr) = scratch.split_at(half);
                if self.ten_bit {
                    let mut bits = 0;
                    for ((pair, u), v) in active.as_chunks_mut::<4>().0.iter_mut().zip(cb.as_chunks::<2>().0).zip(cr.as_chunks::<2>().0) {
                        pair[..2].copy_from_slice(&align(*u, &mut bits));
                        pair[2..].copy_from_slice(&align(*v, &mut bits));
                    }
                    validate_codes(u64::from(bits))?;
                } else {
                    for ((pair, &u), &v) in active.as_chunks_mut::<2>().0.iter_mut().zip(cb).zip(cr) {
                        *pair = [u, v];
                    }
                }
                copied.repacked += active.len() as u64;
            }
        }
        Ok(copied)
    }

    // Independent whole-picture reference for the streaming path.
    #[cfg(test)]
    pub fn pack(self, index: usize, stride: usize, dst: &mut [u8], input: &[u8]) -> Result<(), String> {
        let row = self.row_bytes();
        if self.plane_bytes(index, stride)? != dst.len() || input.len() != self.wire_bytes() {
            return Err("incorrect source or destination plane length".into());
        }
        let (y, uv) = input.split_at(row * self.height);
        if index == 0 {
            for (out, src) in dst.chunks_exact_mut(stride).zip(y.chunks_exact(row)) {
                if self.ten_bit {
                    for (word, sample) in out[..row].as_chunks_mut::<2>().0.iter_mut().zip(src.as_chunks::<2>().0) {
                        *word = p010(*sample)?;
                    }
                } else {
                    out[..row].copy_from_slice(src);
                }
            }
        } else {
            let (u, v) = uv.split_at(uv.len() / 2);
            for ((out, cb), cr) in dst.chunks_exact_mut(stride).zip(u.chunks_exact(row / 2)).zip(v.chunks_exact(row / 2)) {
                if self.ten_bit {
                    for ((pair, u), v) in out[..row].as_chunks_mut::<4>().0.iter_mut().zip(cb.as_chunks::<2>().0).zip(cr.as_chunks::<2>().0) {
                        pair[..2].copy_from_slice(&p010(*u)?);
                        pair[2..].copy_from_slice(&p010(*v)?);
                    }
                } else {
                    for ((pair, &u), &v) in out[..row].as_chunks_mut::<2>().0.iter_mut().zip(cb).zip(cr) {
                        *pair = [u, v];
                    }
                }
            }
        }
        Ok(())
    }
}

const PITCHED_ROWS: usize = 64;

// The active span contains whole little-endian words. A forbidden bit
// survives OR in its lane. Byte arrays need no alignment from CoreVideo.
fn p010_aligned(active: &[u8]) -> bool {
    let (groups, tail) = active.as_chunks::<8>();
    let bits = groups.iter().fold(0_u64, |bits, &group| bits | u64::from_le_bytes(group));
    bits & 0x003f_003f_003f_003f == 0 && tail.iter().step_by(2).all(|byte| byte & 0x3f == 0)
}

// Keep validation (or the planar luma shift) close to the write into
// CoreVideo. For padded planes use the existing vectored I/O boundary.
// The caller has already checked the pitch and the whole mapping.
fn main10_bands(dst: &mut [u8], stride: usize, row: usize) -> impl Iterator<Item = &mut [u8]> {
    let rows = if stride == row { ((512 << 10) / stride).max(1) } else { PITCHED_ROWS };
    dst.chunks_mut(stride.saturating_mul(rows))
}

// Each tight band contains whole rows of little-endian words. A read
// may split a word. Leave its low byte in the mapping until the next
// successful read. Validate P010 or shift planar Y once per complete
// word, before pulling the next fragment into the locked mapping.
fn read_tight_main10(
    reader: &mut dyn Read,
    band: &mut [u8],
    failed: impl Fn(io::Error) -> String,
    process: impl Fn(&mut [u8]) -> Result<(), String>,
) -> Result<(), String> {
    let mut filled = 0;
    while filled < band.len() {
        let first = filled & !1;
        match reader.read(&mut band[filled..]) {
            Ok(0) => return Err(failed(io::ErrorKind::UnexpectedEof.into())),
            Ok(n) if n <= band.len() - filled => filled += n,
            Ok(_) => return Err(failed(io::ErrorKind::InvalidData.into())),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(failed(e)),
        }
        let complete = filled & !1;
        process(&mut band[first..complete])?;
    }
    Ok(())
}

fn align_luma(bytes: &mut [u8]) -> Result<(), String> {
    // Valid lanes have six clear high bits, so a single left shift
    // cannot carry into a neighbour. Check the original lanes before
    // accepting the row. A short read may leave one to three words.
    let (groups, tail) = bytes.as_chunks_mut::<8>();
    let mut bits = 0_u64;
    for group in groups {
        let packed = u64::from_le_bytes(*group);
        bits |= packed;
        *group = (packed << 6).to_le_bytes();
    }
    let mut tail_bits = 0;
    for word in tail.as_chunks_mut::<2>().0 {
        *word = align(*word, &mut tail_bits);
    }
    validate_codes(bits | u64::from(tail_bits))
}

/// Read the selected range in each row, skipping all other bytes and padding.
fn read_rows(reader: &mut dyn Read, dst: &mut [u8], stride: usize, active: std::ops::Range<usize>) -> io::Result<u64> {
    if active == (0..stride) {
        reader.read_exact(dst)?;
        return Ok(dst.len() as u64);
    }
    let mut read = 0;
    for batch in dst.chunks_mut(stride.saturating_mul(PITCHED_ROWS)) {
        // The final chunk can end at the last active byte, with no padding.
        let mut rows = batch.chunks_mut(stride);
        let count = rows.len();
        // Stack descriptors avoid a heap allocation per validation band.
        // Only live descriptors are passed on, including in a short tail.
        let mut slices: [_; PITCHED_ROWS] = std::array::from_fn(|_| {
            let bytes = rows.next().map(|line| &mut line[active.clone()]).unwrap_or_default();
            IoSliceMut::new(bytes)
        });
        let mut rest = &mut slices[..count];
        let mut remaining = count * active.len();
        while remaining != 0 {
            match reader.read_vectored(rest) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) if n > remaining => return Err(io::ErrorKind::InvalidData.into()),
                Ok(n) => {
                    read += n as u64;
                    remaining -= n;
                    // A complete read needs no second walk of the descriptors.
                    if remaining != 0 {
                        IoSliceMut::advance_slices(&mut rest, n);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                    // A prior short read may have stopped within a sample.
                    // Only the unread suffixes are still in the descriptors.
                    for suffix in rest {
                        reader.read_exact(suffix)?;
                        read += suffix.len() as u64;
                    }
                    break;
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(read)
}

// Accumulate before shifting so that a truncated high bit still rejects
// the entire row. The destination stays exclusively locked until validation.
fn align(sample: [u8; 2], bits: &mut u16) -> [u8; 2] {
    let code = u16::from_le_bytes(sample);
    *bits |= code;
    (code << 6).to_le_bytes()
}

fn validate_codes(bits: u64) -> Result<(), String> {
    if bits & 0xfc00_fc00_fc00_fc00 != 0 {
        return Err("expected a low-aligned ten-bit input sample".into());
    }
    Ok(())
}

#[cfg(test)]
fn p010(sample: [u8; 2]) -> Result<[u8; 2], String> {
    let code = u16::from_le_bytes(sample);
    if code > 1023 {
        return Err("expected a low-aligned ten-bit input sample".into());
    }
    Ok((code << 6).to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const TEN: Picture = Picture { width: 4, height: 4, ten_bit: true };

    #[test]
    fn alternating_surface_and_planar_slots_produce_the_same_pitched_planes() {
        for ten_bit in [false, true] {
            let picture = Picture { ten_bit, ..TEN };
            let row = picture.row_bytes();
            let codes = |samples: &[u16], surface: bool| -> Vec<u8> {
                if ten_bit {
                    let shift = if surface { 6 } else { 0 };
                    samples.iter().flat_map(|&sample| (sample << shift).to_le_bytes()).collect()
                } else {
                    samples.iter().map(|&sample| sample as u8).collect()
                }
            };
            let y = [0, 1, 2, 3, 63, 64, 65, 66, 129, 130, 131, 132, 232, 233, 234, 235];
            let mut planar = codes(&y, false);
            planar.extend(codes(&[17, 18, 19, 20, 220, 221, 222, 223], false));
            let mut surface = codes(&y, true);
            surface.extend(codes(&[17, 220, 18, 221, 19, 222, 20, 223], true));
            let frame = json!({"op":"encode.frame", "job":1, "frame":1, "slot":0, "planes":[
                {"offset":64, "size":[4,4], "stride":row, "len":4*row},
                {"offset":64+4*row, "size":[2,2], "stride":row/2, "len":row},
                {"offset":64+5*row, "size":[2,2], "stride":row/2, "len":row}
            ]});
            let mut request = json!({"op":"encode.surface", "job":1, "frame":0, "slot":0,
                "layout": if ten_bit { "p010le" } else { "nv12" }});
            let mut file = Cursor::new(vec![0x7b; 64 + picture.wire_bytes() + 16]);
            for (key, value) in [("roi", json!(null)), ("qp_map", json!([])), ("picture_qp", json!(22))] {
                for mut invalid in [frame.clone(), request.clone()] {
                    invalid[key] = value.clone();
                    assert!(picture.input(&invalid, 64, &mut file, true).is_err());
                }
                let mut nested = frame.clone();
                nested["planes"][0][key] = value;
                assert!(picture.input(&nested, 64, &mut file, true).is_err());
                assert_eq!(file.position(), 0);
            }
            for i in 0..3 {
                request["frame"] = json!(i);
                let (message, data) = if i == 1 { (&frame, &planar) } else { (&request, &surface) };
                file.get_mut()[64..64 + data.len()].copy_from_slice(data);
                let mut input = picture.input(message, 64, &mut file, true).unwrap();
                let mut imported = Import::default();
                for (index, stride) in [(0, row + 2), (1, row + 6)] {
                    let mut actual = vec![0xa5; picture.plane_bytes(index, stride).unwrap()];
                    let mut expected = actual.clone();
                    picture.pack(index, stride, &mut expected, &planar).unwrap();
                    imported.add(picture.fill_plane(index, stride, &mut actual, &mut input).unwrap());
                    assert_eq!(actual, expected);
                }
                assert_eq!(file.position(), 64 + picture.wire_bytes() as u64);
                let report = imported.receipt(std::time::Duration::ZERO);
                let scratch = if i == 1 { planar.len() - row * picture.height } else { 0 };
                assert_eq!(report["slot_bytes"], file.position() - 64);
                assert_eq!(report["scratch_bytes"], scratch);
                assert_eq!(report["repacked_bytes"], if i == 1 && ten_bit { planar.len() } else { scratch });
            }
        }
    }

    #[test]
    fn disposable_trial_matches_the_planar_probe_including_pitched_padding() {
        for ten_bit in [false, true] {
            let picture = Picture { width: 130, height: 72, ten_bit };
            let grey = picture.grey();
            for index in 0..2 {
                let stride = picture.row_bytes() + 2 * (index + 1);
                let mut actual = vec![0xa5; picture.plane_bytes(index, stride).unwrap()];
                let mut expected = actual.clone();
                picture.pack(index, stride, &mut expected, &grey).unwrap();
                let probe = picture.fill_plane(index, stride, &mut actual, &mut Input::Grey).unwrap();
                assert_eq!(probe.slot, 0);
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn planar_reads_cross_batches_without_consuming_padding_or_the_next_slot() {
        struct Fragments<'a>(&'a [u8]);
        impl Read for Fragments<'_> {
            fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
                let n = dst.len().min(7);
                self.0.read(&mut dst[..n])
            }
        }

        for ten_bit in [false, true] {
            let picture = Picture { width: 66, height: 134, ten_bit };
            let bytes = picture.wire_bytes();
            let mut data: Vec<u8> = if ten_bit {
                (0..bytes / 2).flat_map(|i| ((i * 37 % 1024) as u16).to_le_bytes()).collect()
            } else {
                (0..bytes).map(|i| i.wrapping_mul(37) as u8).collect()
            };
            data.extend_from_slice(&[0xde, 0xad]);
            for padding in [0, 10] {
                let mut reader = Fragments(&data);
                let mut input = Input::Planar(&mut reader);
                for index in 0..2 {
                    let stride = picture.row_bytes() + padding * (index + 1);
                    let mut actual = vec![0xa5; picture.plane_bytes(index, stride).unwrap()];
                    let mut expected = actual.clone();
                    picture.pack(index, stride, &mut expected, &data[..bytes]).unwrap();
                    let imported = picture.fill_plane(index, stride, &mut actual, &mut input).unwrap();
                    let payload = (picture.row_bytes() * (actual.len() / stride)) as u64;
                    assert_eq!(imported.slot, payload);
                    assert_eq!(imported.scratch, if index == 1 { payload } else { 0 });
                    assert_eq!(imported.repacked, if index == 1 || ten_bit { payload } else { 0 });
                    assert_eq!(actual, expected);
                }
                assert_eq!(reader.0, &data[bytes..]);
            }
        }
    }

    #[test]
    fn invalid_planar_chroma_stops_before_reading_later_v_rows() {
        let picture = Picture { width: 66, height: 2 * (2 * PITCHED_ROWS + 1), ten_bit: true };
        let row = picture.row_bytes();
        let stride = row + 6;
        let component = row / 2 * (picture.height / 2);
        for plane in [0, component] {
            for band in [0, 1] {
                let mut wire = vec![0; 2 * component];
                // Corrupt the last word of this U or V batch. At least
                // the tail V row must remain unread on either error.
                let end = (band + 1) * PITCHED_ROWS * (row / 2);
                wire[plane + end - 1] = 4;
                let mut src = wire.as_slice();
                let mut dst = vec![0xa5; picture.plane_bytes(1, stride).unwrap()];
                assert!(picture.fill_plane(1, stride, &mut dst, &mut Input::Planar(&mut src)).is_err());
                assert_eq!(src.len(), component - end);
                assert!(dst.chunks_exact(stride).all(|line| line[row..].iter().all(|&b| b == 0xa5)));
            }
        }
    }

    #[test]
    fn planar_failures_in_each_component_stop_before_submission() {
        let y = TEN.row_bytes() * TEN.height;
        let chroma = (TEN.wire_bytes() - y) / 2;
        for end in [y, y + chroma, y + 2 * chroma] {
            let mut wire = TEN.grey();
            let plane = usize::from(end > y);
            let start = if plane == 0 { 0 } else { y };
            let mut dst = vec![0; TEN.plane_bytes(plane, 10).unwrap()];
            let mut short = &wire[start..end - 1];
            assert!(TEN.fill_plane(plane, 10, &mut dst, &mut Input::Planar(&mut short)).is_err());
            let component_start = if plane == 0 { 0 } else { end - chroma };
            for at in [component_start, end - 2] {
                for bit in 10..16 {
                    wire[at..at + 2].copy_from_slice(&(1_u16 << bit).to_le_bytes());
                    let mut invalid = &wire[start..];
                    assert!(TEN.fill_plane(plane, 10, &mut dst, &mut Input::Planar(&mut invalid)).is_err());
                }
                wire[at..at + 2].fill(0);
            }
        }
    }

    #[test]
    fn unnegotiated_patches_and_picture_controls_never_access_the_exchange_slot() {
        let mut file = Cursor::new(vec![0; 128]);
        let patch = json!({"op":"encode.surface_patch","job":1,"frame":2,"slot":0,"previous":1,"spans":[[0,4]]});
        let repeat = json!({"op":"encode.repeat_surface","job":1,"frame":2,"slot":0,"previous":1,"force_idr":true});
        let fresh = json!({"op":"encode.surface","job":1,"frame":2,"slot":0,"layout":"p010le","force_idr":true});
        for request in [patch, repeat, fresh] {
            assert!(TEN.input(&request, 64, &mut file, true).is_err());
            assert_eq!(file.position(), 0);
        }
    }

    #[test]
    fn repeat_never_reads_or_seeks_and_requires_the_previous_display_index() {
        let mut file = Cursor::new(Vec::new());
        let mut r = json!({"op":"encode.repeat_surface","job":1,"frame":2,"slot":0,"previous":1});
        assert!(matches!(TEN.input(&r, 64, &mut file, true), Ok(Input::Repeat)));
        assert!(TEN.input(&r, 64, &mut file, false).is_err());
        r["layout"] = json!("p010le");
        assert!(TEN.input(&r, 64, &mut file, true).is_err());
        r.as_object_mut().unwrap().remove("layout");
        for bad in [0, 2, u64::MAX] {
            r["previous"] = json!(bad);
            assert!(TEN.input(&r, 64, &mut file, true).is_err());
        }
        assert_eq!(file.position(), 0);
    }

    #[test]
    fn fresh_inputs_require_the_exact_slot_position_and_a_representable_end() {
        struct Misplaced;
        impl Read for Misplaced {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("a misplaced cursor cannot supply a picture")
            }
        }
        impl Seek for Misplaced {
            fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
                Ok(63)
            }
        }

        let request = json!({"op":"encode.surface", "job":1, "frame":0, "slot":0, "layout":"p010le"});
        let mut file = Cursor::new(Vec::new());
        let last = u64::MAX - TEN.wire_bytes() as u64;
        assert!(TEN.input(&request, last + 1, &mut file, true).is_err());
        assert_eq!(file.position(), 0);
        assert!(TEN.input(&request, 64, &mut Misplaced, true).is_err());
        let planar = json!({"op":"encode.frame", "job":1, "frame":0, "slot":0, "planes":[
            {"offset":64, "size":[4,4], "stride":8, "len":32},
            {"offset":96, "size":[2,2], "stride":4, "len":8},
            {"offset":104, "size":[2,2], "stride":4, "len":8}
        ]});
        assert!(TEN.input(&planar, 64, &mut Misplaced, true).is_err());
    }

    #[test]
    fn surface_cannot_override_negotiation_or_supply_plane_descriptors() {
        let mut file = Cursor::new(vec![0; TEN.wire_bytes()]);
        let request = json!({"op":"encode.surface", "job":1, "frame":0, "slot":0, "layout":"p010le"});
        let eight = Picture { ten_bit: false, ..TEN };
        assert!(TEN.input(&request, 8, &mut file, false).is_err());
        assert!(eight.input(&request, 8, &mut file, true).is_err());
        for (key, value) in
            [("layout", json!("nv12")), ("layout", Value::Null), ("planes", Value::Null), ("stride", json!(8)), ("colour", json!({"range":"full"}))]
        {
            let mut bad = request.clone();
            bad[key] = value;
            assert!(TEN.input(&bad, 8, &mut file, true).is_err());
        }
        assert_eq!(file.position(), 0);
    }

    #[test]
    fn tight_p010_rejects_low_bits_in_y_u_or_v_and_short_inputs() {
        for index in 0..2 {
            let len = TEN.plane_bytes(index, 8).unwrap();
            let mut dst = vec![0; len];
            let mut data = [0xc0, 0xff].repeat(len / 2);
            TEN.fill_plane(index, 8, &mut dst, &mut Input::Surface(&mut data.as_slice())).unwrap();
            assert_eq!(dst, data);
            for at in [len - 4, len - 2] {
                for bit in 0..6 {
                    data[at] |= 1 << bit;
                    assert!(TEN.fill_plane(index, 8, &mut dst, &mut Input::Surface(&mut data.as_slice())).is_err());
                    data[at] &= 0xc0;
                }
            }
            assert!(TEN.fill_plane(index, 8, &mut dst, &mut Input::Surface(&mut &data[1..])).is_err());
        }
    }

    #[test]
    fn p010_validates_each_lane_and_the_last_pair_without_reading_pitch_padding() {
        let picture = Picture { width: 66, height: 6, ten_bit: true };
        let row = picture.row_bytes();
        for index in 0..2 {
            let len = picture.plane_bytes(index, row).unwrap();
            // Every legitimate bit is set. The last UV row ends with
            // two words outside the last complete group of four.
            let mut wire = [0xc0, 0xff].repeat(len / 2);
            for stride in [row, row + 2] {
                let mut dst = vec![0xff; picture.plane_bytes(index, stride).unwrap()];
                let import = picture.fill_plane(index, stride, &mut dst, &mut Input::Surface(&mut wire.as_slice())).unwrap();
                assert_eq!(import.slot, len as u64);
                assert_eq!((import.scratch, import.repacked), (0, 0));
                for line in dst.chunks_exact(stride) {
                    assert_eq!(&line[..row], &wire[..row]);
                    assert!(line[row..].iter().all(|&byte| byte == 0xff));
                }
                for at in [0, 2, 4, 6, row - 2, row, len - 4, len - 2] {
                    for bit in 0..6 {
                        wire[at] ^= 1 << bit;
                        assert!(picture.fill_plane(index, stride, &mut dst, &mut Input::Surface(&mut wire.as_slice())).is_err());
                        wire[at] ^= 1 << bit;
                    }
                }
            }
        }
    }

    #[test]
    fn padded_main10_luma_keeps_lane_boundaries_and_rejects_each_overflow_bit() {
        let picture = Picture { width: 66, height: 4, ten_bit: true };
        let row = picture.row_bytes();
        let stride = row + 2;
        let y = picture.height * row;
        let mut wire = picture.grey();
        for (i, word) in wire[..y].as_chunks_mut::<2>().0.iter_mut().enumerate() {
            *word = [1023_u16, 0, 513, 1, 64, 940, 1022][i % 7].to_le_bytes();
        }
        let mut expected = vec![0xff; picture.height * stride];
        picture.pack(0, stride, &mut expected, &wire).unwrap();
        // Neither the first active word nor the pitch needs u64 alignment.
        let mut mapping = vec![0xff; 1 + expected.len()];
        let dst = &mut mapping[1..];
        let mut src = wire.as_slice();
        let imported = picture.fill_plane(0, stride, dst, &mut Input::Planar(&mut src)).unwrap();
        assert_eq!(dst, expected.as_slice());
        assert_eq!(src, &wire[y..]);
        assert_eq!(imported.slot, y as u64);
        assert_eq!(imported.scratch, 0);
        assert_eq!(imported.repacked, imported.slot);

        for at in [0, 2, 4, 6, row - 4, row - 2, row, y - 2] {
            for bit in 2..8 {
                wire[at + 1] ^= 1 << bit;
                assert!(picture.fill_plane(0, stride, dst, &mut Input::Planar(&mut wire.as_slice())).is_err());
                wire[at + 1] ^= 1 << bit;
            }
        }
    }

    struct Split<'a> {
        src: &'a [u8],
        step: usize,
    }

    impl Read for Split<'_> {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            let limit = [1_usize, 0, 2, 5, 7][self.step % 5];
            self.step += 1;
            if limit == 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = limit.min(dst.len());
            self.src.read(&mut dst[..n])
        }
    }

    #[test]
    fn tight_p010_rejects_split_invalid_words_before_reading_the_rest_of_either_plane() {
        let row = TEN.row_bytes();
        for index in 0..2 {
            let len = TEN.plane_bytes(index, row).unwrap();
            let mut wire = [0xc0, 0xff, 0x40, 0x01].repeat(len / 4);
            wire.extend([0xde, 0xad]);
            let mut dst = vec![0; len];
            let mut reader = Split { src: &wire, step: 0 };
            let report = TEN.fill_plane(index, row, &mut dst, &mut Input::Surface(&mut reader)).unwrap();
            assert_eq!(dst, &wire[..len]);
            assert_eq!(reader.src, &[0xde, 0xad]);
            assert_eq!(report.slot, len as u64);
            assert_eq!((report.scratch, report.repacked), (0, 0));

            // Reads complete at offsets 1, 3, 8. Neither split word may
            // escape validation or cause a read beyond its completing fragment.
            for (at, stop) in [(0, 3), (2, 8)] {
                wire[at] |= 1;
                let mut bad = Split { src: &wire, step: 0 };
                assert!(TEN.fill_plane(index, row, &mut dst, &mut Input::Surface(&mut bad)).is_err());
                assert_eq!(bad.src, &wire[stop..]);
                wire[at] &= 0xc0;
            }
        }
    }

    #[test]
    fn tight_main10_y_resumes_split_words_and_rejects_bad_fragments_before_refill() {
        let row = TEN.row_bytes();
        let len = row * TEN.height;
        let mut wire = TEN.grey();
        for (i, word) in wire[..len].as_chunks_mut::<2>().0.iter_mut().enumerate() {
            *word = (1 + 67 * i as u16).to_le_bytes();
        }
        let mut expected = vec![0; len];
        TEN.pack(0, row, &mut expected, &wire).unwrap();
        let mut dst = vec![0xff; len];
        let mut reader = Split { src: &wire, step: 0 };
        let report = TEN.fill_plane(0, row, &mut dst, &mut Input::Planar(&mut reader)).unwrap();
        assert_eq!(dst, expected);
        assert_eq!(reader.src, &wire[len..]);
        assert_eq!(report.slot, len as u64);
        assert_eq!(report.repacked, report.slot);
        assert_eq!(report.scratch, 0);

        let mut short = Split { src: &wire[..len - 1], step: 0 };
        assert!(TEN.fill_plane(0, row, &mut dst, &mut Input::Planar(&mut short)).is_err());
        wire[1] |= 4;
        let mut bad = Split { src: &wire, step: 0 };
        assert!(TEN.fill_plane(0, row, &mut dst, &mut Input::Planar(&mut bad)).is_err());
        assert_eq!(bad.src, &wire[3..], "the second successful fragment completes the invalid word");
    }

    #[test]
    fn main10_validation_stops_at_a_bad_band_and_preserves_the_last_row() {
        // Both planes cross the tight read boundary and at least two
        // vectored batches. The final UV row is a short batch.
        let picture = Picture { width: 2048, height: 262, ten_bit: true };
        let row = picture.row_bytes();
        for (index, planar) in [(0, false), (1, false), (0, true)] {
            let len = picture.plane_bytes(index, row).unwrap();
            let mut wire = Vec::with_capacity(len + 2);
            let mut expected = Vec::with_capacity(len);
            for i in 0..len / 2 {
                let code = ((i * 37 + i / 2048) % 1024) as u16;
                wire.extend((if planar { code } else { code << 6 }).to_le_bytes());
                expected.extend((code << 6).to_le_bytes());
            }
            wire.extend([0xab, 0xcd]);
            for stride in [row, row + 6] {
                let mut dst = vec![0xff; picture.plane_bytes(index, stride).unwrap()];
                let fill = |src: &mut &[u8], dst: &mut [u8]| {
                    let mut input = if planar { Input::Planar(src) } else { Input::Surface(src) };
                    picture.fill_plane(index, stride, dst, &mut input)
                };
                let mut src = wire.as_slice();
                fill(&mut src, &mut dst).unwrap();
                assert_eq!(src, &[0xab, 0xcd]);
                for (line, want) in dst.chunks_exact(stride).zip(expected.chunks_exact(row)) {
                    assert_eq!(&line[..row], want);
                    assert!(line[row..].iter().all(|&b| b == 0xff));
                }
                let (byte, mask) = if planar { (1, 0x04) } else { (0, 0x01) };
                for start in [0, len - 2] {
                    wire[start + byte] ^= mask;
                    let mut src = wire.as_slice();
                    assert!(fill(&mut src, &mut dst).is_err());
                    if start == 0 {
                        assert!(src.len() > 2, "read the entire plane before rejecting the first band");
                    }
                    wire[start + byte] ^= mask;
                }
                assert!(fill(&mut &wire[..len - 1], &mut dst).is_err());
            }
        }
    }

    #[test]
    fn pitched_reads_refuse_excess_progress_after_a_short_read() {
        struct Excess(bool);
        impl Read for Excess {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("invalid progress cannot trigger scalar fallback")
            }
            fn read_vectored(&mut self, dst: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
                if std::mem::take(&mut self.0) {
                    dst[0][0] = 1;
                    return Ok(1);
                }
                Ok(dst.iter().map(|row| row.len()).sum::<usize>() + 1)
            }
        }
        let mut dst = [0; 10];
        let err = read_rows(&mut Excess(true), &mut dst, 5, 0..4).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn pitched_reads_resume_after_partial_vector_support_without_replaying_a_prefix() {
        struct Limited<'a> {
            src: &'a [u8],
            prefix: usize,
            error: io::ErrorKind,
        }
        impl Read for Limited<'_> {
            fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
                self.src.read(dst)
            }
            fn read_vectored(&mut self, dst: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
                let n = std::mem::take(&mut self.prefix);
                if n == 0 {
                    return Err(self.error.into());
                }
                self.src.read(&mut dst[0][..n])
            }
        }

        let bytes: Vec<_> = (1..=TEN.wire_bytes() / 2).flat_map(|i| (i as u16).to_le_bytes()).collect();
        let mut wire = bytes.clone();
        wire.extend([0xde, 0xad]);
        let mut src = Limited { src: &wire, prefix: 3, error: io::ErrorKind::Unsupported };
        let mut input = Input::Planar(&mut src);
        let mut receipt = Import::default();
        for (index, stride) in [(0, 10), (1, 14)] {
            let mut actual = vec![0xff; TEN.plane_bytes(index, stride).unwrap()];
            let mut expected = actual.clone();
            TEN.pack(index, stride, &mut expected, &bytes).unwrap();
            receipt.add(TEN.fill_plane(index, stride, &mut actual, &mut input).unwrap());
            assert_eq!(actual, expected);
        }
        assert_eq!(src.src, &[0xde, 0xad]);
        assert_eq!(receipt.slot, bytes.len() as u64);
        assert_eq!(receipt.repacked, receipt.slot);
        assert_eq!(receipt.scratch, receipt.slot / 3);

        let mut failed = Limited { src: &wire, prefix: 3, error: io::ErrorKind::BrokenPipe };
        let mut dst = vec![0; TEN.plane_bytes(0, 10).unwrap()];
        assert!(TEN.fill_plane(0, 10, &mut dst, &mut Input::Planar(&mut failed)).is_err());
        assert_eq!(failed.src, &wire[3..]);
    }

    #[test]
    fn submitted_planes_end_at_the_final_active_byte_even_in_a_one_row_uv_batch() {
        for ten_bit in [false, true] {
            let picture = Picture { width: 6, height: 130, ten_bit };
            let row = picture.row_bytes();
            let mut wire = Vec::new();
            for i in 0..picture.width * picture.height * 3 / 2 {
                if ten_bit {
                    let code = ((i * 37) % 1024) as u16;
                    wire.extend((code << 6).to_le_bytes());
                } else {
                    wire.push(i as u8);
                }
            }
            wire.extend([0xde, 0xad]);
            let mut src = wire.as_slice();
            for (index, scale, padding) in [(0, 1, 2), (1, 2, 10)] {
                let stride = row + padding;
                let rows = picture.height / scale;
                let span = picture.span(index, picture.width / scale, rows, stride).unwrap();
                assert_eq!(span, (rows - 1) * stride + row);
                let mut dst = vec![0xa5; span];
                let before = src;
                assert!(picture.fill_plane(index, stride, &mut dst[..span - 1], &mut Input::Surface(&mut src)).is_err());
                assert_eq!(src, before);
                let part = picture.fill_plane(index, stride, &mut dst, &mut Input::Surface(&mut src)).unwrap();
                assert_eq!(part.slot, (row * rows) as u64);
                assert_eq!((part.scratch, part.repacked), (0, 0));
                for (line, expected) in dst.chunks(stride).zip(before.chunks_exact(row)) {
                    assert_eq!(&line[..row], expected);
                    assert!(line[row..].iter().all(|&byte| byte == 0xa5));
                }
                if ten_bit {
                    let mut bad = before[..rows * row].to_vec();
                    bad[rows * row - 2] |= 1;
                    assert!(picture.fill_plane(index, stride, &mut dst, &mut Input::Surface(&mut bad.as_slice())).is_err());
                }
            }
            assert_eq!(src, &[0xde, 0xad]);
        }
    }

    #[test]
    fn padded_reads_resume_within_a_row_and_across_batches() {
        struct Fragments<'a>(&'a [u8]);
        impl Read for Fragments<'_> {
            fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
                let n = dst.len().min(3);
                self.0.read(&mut dst[..n])
            }
        }
        let picture = Picture { width: 4, height: 134, ten_bit: false };
        let data: Vec<_> = (0..picture.wire_bytes()).map(|i| i as u8).collect();
        let mut src = Fragments(&data);
        let mut dst = vec![0xa5; picture.height * 7];
        picture.fill_plane(0, 7, &mut dst, &mut Input::Surface(&mut src)).unwrap();
        for (row, expected) in dst.chunks_exact(7).zip(data.chunks_exact(4)) {
            assert_eq!(&row[..4], expected);
            assert_eq!(&row[4..], &[0xa5; 3]);
        }
        assert_eq!(src.0, &data[picture.height * 4..]);
        let mut short = &src.0[1..];
        let mut uv = vec![0xa5; picture.height / 2 * 5];
        assert!(picture.fill_plane(1, 5, &mut uv, &mut Input::Surface(&mut short)).is_err());
    }

    #[test]
    fn p010_preserves_low_bits_chroma_order_and_independent_row_padding() {
        let y = [0u16, 1, 2, 3, 63, 64, 65, 66, 255, 256, 257, 511, 512, 940, 960, 1023];
        let u = [511u16, 512, 513, 514];
        let v = [960u16, 941, 129, 64];
        let wire: Vec<_> = y.into_iter().chain(u).chain(v).flat_map(u16::to_le_bytes).collect();
        // Include the trailing padding in the reference to check its sentinel.
        let mut luma = vec![0xa5; TEN.span(0, 4, 4, 10).unwrap() + 2];
        let mut chroma = vec![0xa5; TEN.span(1, 2, 2, 14).unwrap() + 6];
        TEN.pack(0, 10, &mut luma, &wire).unwrap();
        TEN.pack(1, 14, &mut chroma, &wire).unwrap();
        let codes = |data: &[u8], stride| {
            let mut out = Vec::new();
            for row in data.chunks_exact(stride) {
                assert!(row[8..].iter().all(|&byte| byte == 0xa5));
                for word in row[..8].as_chunks::<2>().0 {
                    let value = u16::from_le_bytes(*word);
                    assert_eq!(value & 63, 0);
                    out.push(value >> 6);
                }
            }
            out
        };
        assert_eq!(codes(&luma, 10), y);
        assert_eq!(codes(&chroma, 14), [u[0], v[0], u[1], v[1], u[2], v[2], u[3], v[3]]);
    }

    #[test]
    fn rejects_out_of_range_codes_in_any_plane_and_unsafe_mappings() {
        for (index, byte) in [(0, 30), (1, 38), (1, 46)] {
            let mut bad = TEN.grey();
            bad[byte..byte + 2].copy_from_slice(&1024u16.to_le_bytes());
            let mut dst = vec![0; if index == 0 { 32 } else { 16 }];
            assert!(TEN.pack(index, 8, &mut dst, &bad).is_err());
        }
        for stride in [0, 4, 7, 9, usize::MAX - 1, isize::MAX as usize / 2 + 1] {
            assert!(TEN.span(0, 4, 4, stride).is_err());
            assert!(TEN.span(1, 2, 2, stride).is_err());
        }
        assert!(TEN.span(1, 4, 2, 8).is_err());
        assert!(TEN.span(0, 4, 3, 8).is_err());
        assert!(TEN.pack(1, 8, &mut [0; 15], &TEN.grey()).is_err());
        assert!(TEN.pack(0, 8, &mut [0; 32], &TEN.grey()[1..]).is_err());
    }

    #[test]
    fn wire_strides_count_bytes_and_planes_cannot_escape_the_slot() {
        let planes = json!([
            {"offset": 64, "size": [4,4], "stride": 8, "len": 32},
            {"offset": 96, "size": [2,2], "stride": 4, "len": 8},
            {"offset": 104, "size": [2,2], "stride": 4, "len": 8}
        ]);
        assert!(TEN.validate_planes(&planes, 64).is_ok());
        assert!(TEN.validate_planes(&planes, 0).is_err());
        for size in [json!([2]), json!([2, 2, 1]), json!([2.0, 2]), json!(["2", 2]), json!([2, 3])] {
            let mut bad = planes.clone();
            bad[1]["size"] = size;
            assert!(TEN.validate_planes(&bad, 64).is_err());
        }
        for (i, field, value) in [(0usize, "stride", 4), (1, "stride", 2), (1, "len", 4), (2, "offset", 96), (2, "len", 9)] {
            let mut bad = planes.clone();
            bad[i][field] = json!(value);
            assert!(TEN.validate_planes(&bad, 64).is_err());
        }
        let mut overflow = planes;
        overflow[0]["offset"] = json!(u64::MAX);
        assert!(TEN.validate_planes(&overflow, u64::MAX).is_err());
    }

    #[test]
    fn nv12_retains_eight_bit_codes_and_interleaves_uv() {
        let picture = Picture { width: 4, height: 2, ten_bit: false };
        let input = [16, 17, 18, 19, 235, 234, 233, 232, 20, 21, 220, 221];
        let (mut y, mut uv) = ([0; 10], [0; 6]);
        picture.pack(0, 5, &mut y, &input).unwrap();
        picture.pack(1, 6, &mut uv, &input).unwrap();
        assert_eq!(y, [16, 17, 18, 19, 0, 235, 234, 233, 232, 0]);
        assert_eq!(uv, [20, 220, 21, 221, 0, 0]);
    }
}
