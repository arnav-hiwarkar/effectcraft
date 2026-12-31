//! Tight planar Y, U, V or pipe-ready NV12/P010LE in the same exchange slots.
//! Strides and offsets are in bytes.
#[cfg(windows)]
use super::windows::FileExt;
use std::fs::File;
#[cfg(unix)]
use std::os::unix::fs::FileExt;

use super::{Input, Open, Refusal, Region, Result, Surface, invalid};

const HOLD_BLOCK: usize = 64 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Retained {
    Planar,
    Surface,
}

pub(super) struct Picture {
    pub bytes: Vec<u8>,
    chroma: Vec<u8>,
    retained: Option<Retained>,
    pub(super) planar_repeat: bool,
}

impl Picture {
    pub fn black(p: &Open) -> Self {
        let len = p.picture_len() as usize;
        let ten = p.bit_depth == 10;
        let mut bytes = vec![0; len];
        // P010 black and neutral chroma are 64 and 512 in bits 15..6.
        let (y, uv) = bytes.split_at_mut(len * 2 / 3);
        for (plane, code) in [(y, 16), (uv, 128)] {
            if ten {
                plane.iter_mut().skip(1).step_by(2).for_each(|b| *b = code);
            } else {
                plane.fill(code);
            }
        }
        Self { bytes, chroma: Vec::new(), retained: None, planar_repeat: false }
    }

    /// Give adaptive encoders motion during the B probe. Write only
    /// the high luma byte of P010, preserving its low six padding bits.
    pub fn probe_motion(&mut self, p: &Open, index: u64) {
        let stride = p.sample_bytes() as usize;
        let x = (index as usize * 4) % 64;
        for row in self.bytes.chunks_exact_mut(p.width as usize * stride).take(p.height as usize) {
            for (col, code) in row.iter_mut().skip(stride - 1).step_by(stride).take(80).enumerate() {
                *code = if (x..x + 16).contains(&col) { 192 } else { 16 };
            }
        }
    }

    // Track the last accepted source even when its bytes are with the
    // writer. A planar source alone grants neither repeat nor patch rights.
    pub(super) fn source(&self) -> Option<Retained> {
        self.retained
    }

    // The writer temporarily owns the allocation. Never interpret an
    // absent or partial return as a complete picture, even for a repeat.
    fn require_buffer(&self, plan: &Open) -> Result<()> {
        if self.bytes.len() as u64 != plan.picture_len() {
            return Err(invalid("incomplete picture writer allocation"));
        }
        Ok(())
    }

    // The original writer allocation stays immutable. Repeats validate
    // their ordinal and slot without a copy. A fresh submission must pack
    // to exactly those same bytes before it can authorize another packet.
    pub fn verify_hold(&mut self, scratch: &mut Option<Vec<u8>>, file: &File, plan: &Open, index: usize, input: Input<'_>) -> Result<Region> {
        self.require_buffer(plan)?;
        let planes = match input {
            Input::Repeat { .. } => return self.read(file, plan, index, input),
            Input::Patch { .. } => return Err(invalid(Refusal::ImmutableAnchor.message())),
            Input::Planar(planes) => planes,
            Input::Surface(layout) => {
                let slot = plan.slots.get(index).ok_or_else(|| invalid("unknown slot"))?;
                if layout != Surface::for_depth(plan.bit_depth) || slot.input.len != self.bytes.len() as u64 {
                    return Err(invalid("held surface does not match the open format"));
                }
                // The original was fully validated, including P010 padding.
                // Compare all bytes in place without allocating a second surface.
                let mut offset = slot.input.offset;
                self.chroma.resize(self.bytes.len().min(HOLD_BLOCK), 0);
                for expected in self.bytes.chunks(HOLD_BLOCK) {
                    let block = &mut self.chroma[..expected.len()];
                    file.read_exact_at(block, offset)?;
                    if block != expected {
                        return Err(invalid("held movie picture changed"));
                    }
                    offset += expected.len() as u64;
                }
                self.retained = Some(Retained::Surface);
                return Ok(slot.out);
            }
        };
        let slot = plan.slot(index, planes)?;
        let (y, uv) = self.bytes.split_at(self.bytes.len() * 2 / 3);
        let block = scratch.get_or_insert_with(|| vec![0; y.len().min(HOLD_BLOCK)]);
        // Each chunk spans a whole number of Y samples or UV pairs.
        // Compare the original planar words to decoded P010 values. Shifting
        // unvalidated input left could discard illegal bits above bit nine.
        for (plane, packed, lanes, component) in [(&planes[0], y, 1, 0), (&planes[1], uv, 2, 0), (&planes[2], uv, 2, 1)] {
            let mut offset = plane.offset;
            for part in packed.chunks(block.len() * lanes) {
                let raw = &mut block[..part.len() / lanes];
                file.read_exact_at(raw, offset)?;
                let same = if plan.bit_depth == 10 {
                    let at = component * 2;
                    raw.as_chunks::<2>().0.iter()
                        .zip(part.chunks_exact(2 * lanes))
                        .all(|(src, dst)| u16::from_le_bytes([src[0], src[1]]) == u16::from_le_bytes([dst[at], dst[at + 1]]) >> 6)
                } else if lanes == 1 {
                    raw == part
                } else {
                    raw.iter().eq(part.iter().skip(component).step_by(lanes))
                };
                if !same {
                    return Err(invalid("held movie picture changed"));
                }
                offset += raw.len() as u64;
            }
        }
        self.retained = Some(Retained::Planar);
        Ok(slot.out)
    }

    pub fn read(&mut self, file: &File, plan: &Open, index: usize, input: Input<'_>) -> Result<Region> {
        let retained = self.retained.take();
        self.require_buffer(plan)?;
        match input {
            Input::Repeat { previous, frame } => {
                // The writer returns the exact input allocation after each
                // successful pipe write. The exchange slot may be overwritten.
                let allowed = match retained {
                    Some(Retained::Surface) => true,
                    Some(Retained::Planar) => self.planar_repeat,
                    None => false,
                };
                if !allowed || previous.checked_add(1) != Some(frame) {
                    return Err(invalid("no matching retained surface"));
                }
                let slot = plan.slots.get(index).ok_or_else(|| invalid("unknown slot"))?;
                self.retained = retained;
                Ok(slot.out)
            }
            Input::Patch { previous, frame, spans } => {
                // Only the previous pipe allocation is a baseline. The new
                // exchange slot may still contain unrelated planar bytes.
                if retained != Some(Retained::Surface) || previous.checked_add(1) != Some(frame) || !(1..=128).contains(&spans.len()) {
                    return Err(invalid("invalid surface patch source or span count"));
                }
                let slot = plan.slots.get(index).ok_or_else(|| invalid("unknown slot"))?;
                let mut end = 0;
                for &[lo, hi] in spans {
                    if lo < end || lo >= hi || (lo | hi) & 1 != 0 || u64::from(hi) > slot.input.len {
                        return Err(invalid("invalid surface patch bounds"));
                    }
                    end = hi;
                }
                for &[lo, hi] in spans {
                    let dst = self.bytes.get_mut(lo as usize..hi as usize).ok_or_else(|| invalid("surface patch exceeds picture"))?;
                    file.read_exact_at(dst, slot.input.offset + u64::from(lo))?;
                    if plan.bit_depth == 10 && dst.as_chunks::<2>().0.iter().any(|word| word[0] & 0x3f != 0) {
                        return Err(invalid("surface patch has nonzero P010LE padding"));
                    }
                }
                self.retained = Some(Retained::Surface);
                Ok(slot.out)
            }
            Input::Planar(planes) => {
                let slot = plan.slot(index, planes)?;
                let y_len = self.bytes.len() * 2 / 3;
                let (y, uv) = self.bytes.split_at_mut(y_len);
                file.read_exact_at(y, slot.input.offset)?;
                // Allocate once, only if this job ever submits a planar frame.
                self.chroma.resize(uv.len(), 0);
                file.read_exact_at(&mut self.chroma, slot.input.offset + y.len() as u64)?;
                pack(y, &self.chroma, uv, plan.bit_depth == 10)?;
                // Only the successfully validated, pipe-ready allocation
                // may be repeated. Neither exchange slot is a baseline.
                self.retained = Some(Retained::Planar);
                Ok(slot.out)
            }
            Input::Surface(layout) => {
                if layout != Surface::for_depth(plan.bit_depth) {
                    return Err(invalid("surface layout does not match the open format"));
                }
                // Open validated the exact input length and disjoint regions.
                let slot = plan.slots.get(index).ok_or_else(|| invalid("unknown slot"))?;
                file.read_exact_at(&mut self.bytes, slot.input.offset)?;
                if layout == Surface::P010le {
                    // Reduce the low bytes across Y and UV without rewriting any samples.
                    let low = self.bytes.as_chunks::<2>().0.iter().fold(0, |bits, word| bits | word[0]);
                    if low & 0x3f != 0 {
                        return Err(invalid("expected high-aligned P010LE samples"));
                    }
                }
                self.retained = Some(Retained::Surface);
                Ok(slot.out)
            }
        }
    }
}

fn p010(word: &[u8]) -> Result<[u8; 2]> {
    let code = u16::from_le_bytes([word[0], word[1]]);
    if code > 1023 {
        return Err(invalid("expected low-aligned ten-bit samples"));
    }
    Ok((code << 6).to_le_bytes())
}

fn pack(y: &mut [u8], chroma: &[u8], uv: &mut [u8], ten: bool) -> Result<()> {
    let (u, v) = chroma.split_at(chroma.len() / 2);
    if ten {
        for word in y.as_chunks_mut::<2>().0.iter_mut() {
            let shifted = p010(word)?;
            word.copy_from_slice(&shifted);
        }
        for ((dst, u), v) in uv.as_chunks_mut::<4>().0.iter_mut().zip(u.as_chunks::<2>().0.iter()).zip(v.as_chunks::<2>().0.iter()) {
            dst[..2].copy_from_slice(&p010(u)?);
            dst[2..].copy_from_slice(&p010(v)?);
        }
    } else {
        for ((dst, &u), &v) in uv.as_chunks_mut::<2>().0.iter_mut().zip(u).zip(v) {
            dst.copy_from_slice(&[u, v]);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Plane, Request};
    use super::*;
    use serde_json::json;

    #[test]
    fn surface_requests_cannot_override_the_slot_layout() {
        let mut raw = json!({"op":"encode.surface","job":1,"frame":0,"slot":0,"layout":"nv12"});
        for malformed in [json!(0), json!({"nv12":null})] {
            let mut request = raw.clone();
            request["layout"] = malformed;
            assert!(serde_json::from_value::<Request>(request).is_err());
        }
        raw["planes"] = json!([]);
        assert!(serde_json::from_value::<Request>(raw.clone()).is_err());
        raw.as_object_mut().unwrap().remove("planes");
        raw["stride"] = json!(256);
        assert!(serde_json::from_value::<Request>(raw).is_err());
    }

    #[test]
    fn mixed_slots_preserve_pipe_bytes_and_reject_bad_surfaces() -> Result<()> {
        let path = std::env::temp_dir().join(format!("hwencode-slots-{}", std::process::id()));
        let file = File::create_new(&path)?;
        for (profile, depth, layout, wrong) in [("main", 8, "nv12", Surface::P010le), ("main10", 10, "p010le", Surface::Nv12)] {
            let ten = depth == 10;
            let stride = if ten { 256u32 } else { 128 };
            let y = u64::from(stride) * 128;
            let len = y * 3 / 2;
            let at = len + 4096;
            let plan: Open = serde_json::from_value(json!({
                "job":1,"device":"qsv","codec":"hevc","profile":profile,"bit_depth":depth,
                "width":128,"height":128,"rate":[30,1],"bitrate_kbps":1000,"keyint":30,
                "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
                "slots":[
                    {"in":{"offset":0,"len":len},"out":{"offset":len,"len":4096}},
                    {"in":{"offset":at,"len":len},"out":{"offset":at+len,"len":4096}}
                ]
            }))
            .unwrap();
            file.set_len(at * 2)?;
            plan.validate("qsv", file.metadata()?.len())?;
            let Request::Surface { slot, layout, .. } = serde_json::from_value(json!({
                "op":"encode.surface","job":1,"frame":0,"slot":1,"layout":layout
            }))
            .unwrap() else {
                panic!("expected surface")
            };
            let planes = [
                Plane { offset: 0, stride, size: [128, 128], len: y },
                Plane { offset: y, stride: stride / 2, size: [64, 64], len: y / 4 },
                Plane { offset: y + y / 4, stride: stride / 2, size: [64, 64], len: y / 4 },
            ];
            let mut planar = Vec::new();
            for (count, code) in [(128u16 * 128, 85u16), (64 * 64, 99), (64 * 64, 176)] {
                for i in 0..count {
                    if ten {
                        planar.extend((code * 4 + i % 4).to_le_bytes());
                    } else {
                        planar.push((code + i % 4) as u8);
                    }
                }
            }
            file.write_all_at(&planar, 0)?;
            let mut oracle = Picture::black(&plan);
            oracle.read(&file, &plan, 0, Input::Planar(&planes))?;
            file.write_all_at(&oracle.bytes, at)?;
            let mut picture = Picture::black(&plan);
            let repeat = || Input::Repeat { previous: 0, frame: 1 };
            assert!(picture.read(&file, &plan, 0, repeat()).is_err());
            let out = picture.read(&file, &plan, slot, Input::Surface(layout))?;
            assert_eq!(out.offset, plan.slots[slot].out.offset);
            assert_eq!(picture.bytes, oracle.bytes);
            assert_eq!(picture.chroma.capacity(), 0);
            {
                let mut scratch = None;
                picture.verify_hold(&mut scratch, &file, &plan, 0, repeat())?;
                picture.verify_hold(&mut scratch, &file, &plan, slot, Input::Surface(layout))?;
                assert!(scratch.is_none());
                assert!(picture.verify_hold(&mut scratch, &file, &plan, slot, Input::Surface(wrong)).is_err());
                if ten {
                    // Change only the least significant *visible* sample bit.
                    file.write_all_at(&[oracle.bytes[y as usize] ^ 0x40], at + y)?;
                    assert!(picture.verify_hold(&mut scratch, &file, &plan, slot, Input::Surface(layout)).is_err());
                    file.write_all_at(&oracle.bytes, at)?;
                }
                picture.verify_hold(&mut scratch, &file, &plan, 0, Input::Planar(&planes))?;
                assert!(picture.verify_hold(&mut scratch, &file, &plan, 0, repeat()).is_err());
                for offset in [0, y, y + y / 4, len - 1] {
                    let byte = planar[offset as usize];
                    file.write_all_at(&[byte ^ 1], offset)?;
                    assert!(picture.verify_hold(&mut scratch, &file, &plan, 0, Input::Planar(&planes)).is_err());
                    file.write_all_at(&[byte], offset)?;
                }
                if ten {
                    file.write_all_at(&[planar[1] | 4], 1)?;
                    assert!(picture.verify_hold(&mut scratch, &file, &plan, 0, Input::Planar(&planes)).is_err());
                    file.write_all_at(&[planar[1]], 1)?;
                }
                picture.verify_hold(&mut scratch, &file, &plan, slot, Input::Surface(layout))?;
                // Flip the least significant *sample* bit of the last
                // chroma value. Valid P010 padding must not hide the change.
                let offset = if ten { len - 2 } else { len - 1 };
                let mask = if ten { 0x40 } else { 1 };
                file.write_all_at(&[oracle.bytes[offset as usize] ^ mask], at + offset)?;
                assert!(picture.verify_hold(&mut scratch, &file, &plan, slot, Input::Surface(layout)).is_err());
                assert_eq!(picture.bytes, oracle.bytes);
                file.write_all_at(&oracle.bytes, at)?;
            }
            // Change both planes in a different slot. Unwritten bytes
            // there are poison and must never enter the retained picture.
            fn patch(spans: &[[u32; 2]]) -> Input<'_> {
                Input::Patch { previous: 0, frame: 1, spans }
            }
            let spans = [[0, 2], [y as u32, y as u32 + 2], [len as u32 - 2, len as u32]];
            let mut expected = oracle.bytes.clone();
            for [lo, hi] in spans {
                expected[lo as usize..hi as usize].copy_from_slice(&[64, 137]);
                file.write_all_at(&[64, 137], u64::from(lo))?;
            }
            // The identical, well-formed patch must fail on a held
            // picture without changing even the first span of the anchor.
            assert!(picture.verify_hold(&mut None, &file, &plan, 0, patch(&spans)).is_err());
            assert_eq!(picture.bytes, oracle.bytes);
            picture.verify_hold(&mut None, &file, &plan, slot, repeat())?;
            picture.read(&file, &plan, 0, patch(&spans))?;
            assert_eq!(picture.bytes, expected);
            picture.read(&file, &plan, slot, Input::Repeat { previous: 1, frame: 2 })?;
            assert_eq!(picture.bytes, expected);
            for bad in [&[][..], &[[1, 2]][..], &[[0, 4], [2, 6]][..], &[[0, len as u32 + 2]][..]] {
                picture.read(&file, &plan, slot, Input::Surface(layout))?;
                assert!(picture.read(&file, &plan, 0, patch(bad)).is_err());
                assert!(picture.read(&file, &plan, 0, patch(&spans)).is_err());
            }
            if ten {
                picture.read(&file, &plan, slot, Input::Surface(layout))?;
                file.write_all_at(&[1], y)?;
                assert!(picture.read(&file, &plan, 0, patch(&spans)).is_err());
            }
            file.write_all_at(&planar, 0)?;
            picture.read(&file, &plan, slot, Input::Surface(layout))?;
            // Slot zero contains planar bytes, not the most recent surface.
            let other = picture.read(&file, &plan, 0, repeat())?;
            assert_eq!(other.offset, plan.slots[0].out.offset);
            assert_eq!(picture.bytes, oracle.bytes);
            assert!(picture.read(&file, &plan, 0, Input::Repeat { previous: 0, frame: 2 }).is_err());
            picture.read(&file, &plan, slot, Input::Surface(layout))?;
            file.write_all_at(&[0, 0], 0)?;
            picture.read(&file, &plan, 0, Input::Planar(&planes))?;
            assert_ne!(picture.bytes, oracle.bytes);
            assert!(matches!(picture.source(), Some(Retained::Planar)));
            assert!(picture.read(&file, &plan, slot, repeat()).is_err());
            picture.planar_repeat = true;
            file.write_all_at(&planar, 0)?;
            picture.read(&file, &plan, 0, Input::Planar(&planes))?;
            // Neither slot is needed to reproduce the packed Y and UV.
            file.write_all_at(&[0, 0], 0)?;
            picture.read(&file, &plan, 0, repeat())?;
            picture.read(&file, &plan, slot, Input::Repeat { previous: 1, frame: 2 })?;
            assert_eq!(picture.bytes, oracle.bytes);
            assert!(matches!(picture.source(), Some(Retained::Planar)));
            let wrong_origin = Input::Patch { previous: 2, frame: 3, spans: &spans };
            assert!(picture.read(&file, &plan, slot, wrong_origin).is_err());
            picture.read(&file, &plan, slot, Input::Surface(layout))?;
            assert_eq!(picture.bytes, oracle.bytes);
            assert!(picture.read(&file, &plan, slot, Input::Surface(wrong)).is_err());
            let unknown = serde_json::from_value(json!("nv21")).unwrap();
            assert!(picture.read(&file, &plan, slot, Input::Surface(unknown)).is_err());
            assert!(picture.read(&file, &plan, slot + 1, Input::Surface(layout)).is_err());
            if ten {
                for offset in [0, y, len - 2] {
                    file.write_all_at(&[0x20], at + offset)?;
                    assert!(picture.read(&file, &plan, slot, Input::Surface(layout)).is_err());
                    file.write_all_at(&[0], at + offset)?;
                }
            }
            file.set_len(at + len - 1)?;
            assert!(picture.read(&file, &plan, slot, Input::Surface(layout)).is_err());
        }
        drop(file);
        std::fs::remove_file(path)
    }

    #[test]
    fn held_surface_checks_the_partial_final_block_and_short_reads() -> Result<()> {
        let path = std::env::temp_dir().join(format!("hwencode-held-{}", std::process::id()));
        let file = File::create_new(&path)?;
        let len = 320u64 * 240 * 3;
        let plan: Open = serde_json::from_value(json!({
            "job":1,"device":"vaapi","codec":"hevc","profile":"main10","bit_depth":10,
            "width":320,"height":240,"rate":[30,1],"bitrate_kbps":1000,"keyint":30,
            "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
            "slots":[{"in":{"offset":0,"len":len},"out":{"offset":len,"len":4096}}]
        }))
        .unwrap();
        file.set_len(len + 4096)?;
        plan.validate("vaapi", file.metadata()?.len())?;
        let mut picture = Picture::black(&plan);
        let surface = || Input::Surface(Surface::P010le);
        file.write_all_at(&picture.bytes, 0)?;
        picture.read(&file, &plan, 0, surface())?;
        let mut scratch = None;
        picture.verify_hold(&mut scratch, &file, &plan, 0, surface())?;
        assert!(scratch.is_none() && picture.chroma.len() < picture.bytes.len());
        let repeat = || Input::Repeat { previous: 0, frame: 1 };
        let anchor = std::mem::take(&mut picture.bytes);
        assert!(picture.verify_hold(&mut scratch, &file, &plan, 0, repeat()).is_err());
        picture.bytes = anchor;
        picture.read(&file, &plan, 0, surface())?;
        picture.bytes.truncate(len as usize - 2);
        assert!(picture.read(&file, &plan, 0, repeat()).is_err());
        picture.bytes.extend_from_slice(&[0, 128]);
        assert!(picture.read(&file, &plan, 0, repeat()).is_err());
        picture.read(&file, &plan, 0, surface())?;
        for offset in [0, 65535, 65536, len - 1] {
            let original = picture.bytes[offset as usize];
            file.write_all_at(&[original ^ 0x40], offset)?;
            assert!(picture.verify_hold(&mut scratch, &file, &plan, 0, surface()).is_err());
            file.write_all_at(&[original], offset)?;
        }
        file.set_len(len - 1)?;
        assert!(picture.verify_hold(&mut scratch, &file, &plan, 0, surface()).is_err());
        drop(file);
        std::fs::remove_file(path)
    }

    #[test]
    fn planar_hold_checks_partial_blocks_in_both_chroma_planes() -> Result<()> {
        let path = std::env::temp_dir().join(format!("hwencode-planar-held-{}", std::process::id()));
        let file = File::create_new(&path)?;
        let y = 672u64 * 360 * 2;
        let len = y * 3 / 2;
        let plan: Open = serde_json::from_value(json!({
            "job":1,"device":"nvenc","codec":"hevc","profile":"main10","bit_depth":10,
            "width":672,"height":360,"rate":[30,1],"bitrate_kbps":1000,"keyint":30,
            "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
            "slots":[{"in":{"offset":0,"len":len},"out":{"offset":len,"len":4096}}]
        }))
        .unwrap();
        file.set_len(len + 4096)?;
        plan.validate("nvenc", file.metadata()?.len())?;
        let planes = [
            Plane { offset: 0, stride: 1344, size: [672, 360], len: y },
            Plane { offset: y, stride: 672, size: [336, 180], len: y / 4 },
            Plane { offset: y + y / 4, stride: 672, size: [336, 180], len: y / 4 },
        ];
        let planar = || Input::Planar(&planes);
        let mut picture = Picture::black(&plan);
        for plane in &planes {
            file.write_all_at(&[255, 3], plane.offset + plane.len - 2)?;
        }
        picture.read(&file, &plan, 0, planar())?;
        let mut scratch = None;
        picture.verify_hold(&mut scratch, &file, &plan, 0, planar())?;
        assert!(scratch.as_ref().unwrap().len() < y as usize / 4);
        let anchor = std::mem::take(&mut picture.bytes);
        assert!(picture.verify_hold(&mut scratch, &file, &plan, 0, planar()).is_err());
        picture.bytes = anchor;
        for plane in &planes {
            let last = plane.offset + plane.len - 2;
            file.write_all_at(&[254], last)?;
            assert!(picture.verify_hold(&mut scratch, &file, &plan, 0, planar()).is_err());
            file.write_all_at(&[255], last)?;
        }
        file.set_len(len - 1)?;
        assert!(picture.verify_hold(&mut scratch, &file, &plan, 0, planar()).is_err());
        drop(file);
        std::fs::remove_file(path)
    }

    #[test]
    fn p010_preserves_low_bits_and_interleaves_u_first() {
        let mut y = [1, 0, 255, 3, 0, 1, 0, 0];
        let mut uv = [0; 8];
        pack(&mut y, &[1, 2, 2, 0, 3, 0, 4, 0], &mut uv, true).unwrap();
        assert_eq!(y, [64, 0, 192, 255, 0, 64, 0, 0]);
        assert_eq!(uv, [64, 128, 192, 0, 128, 0, 0, 1]);
        assert!(pack(&mut [0, 4], &[0; 4], &mut uv, true).is_err());
        assert!(pack(&mut [0, 0], &[0, 0, 0, 4], &mut uv, true).is_err());
    }

    #[test]
    fn nv12_preserves_luma_and_chroma_order() {
        let mut y = [1, 2, 3, 4];
        let mut uv = [0; 4];
        pack(&mut y, &[5, 6, 7, 8], &mut uv, false).unwrap();
        assert_eq!(y, [1, 2, 3, 4]);
        assert_eq!(uv, [5, 7, 6, 8]);
    }
}
