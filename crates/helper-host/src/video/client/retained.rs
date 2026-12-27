//! A compact, exact copy of one pipe-ready surface. This lives outside the
//! exchange, so a slot can be recycled while the writer owns the predecessor.
use super::patch;
use super::sparse::pattern;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Feature {
    Supported,
    Refused { reason: String },
}

#[derive(Deserialize)]
pub(super) struct Capabilities {
    repeat_surface: Feature,
    planar_repeat: Feature,
    surface_patch: Feature,
    roi: Feature,
    qp_map: Feature,
    picture_qp: Feature,
    // Future picture controls require an explicit policy before substituting
    // an input operation. Keep ordinary uploads available in the meantime.
    #[serde(flatten)]
    other: std::collections::HashMap<String, serde::de::IgnoredAny>,
}

impl Capabilities {
    pub(super) fn permits_repeat(&self, planar: bool, patch: bool) -> bool {
        self.other.is_empty()
            && matches!(self.repeat_surface, Feature::Supported)
            && matches!(self.planar_repeat, Feature::Supported) == planar
            && matches!(self.surface_patch, Feature::Supported) == patch
            && [&self.roi, &self.qp_map, &self.picture_qp]
                .into_iter()
                .all(|feature| matches!(feature, Feature::Refused { reason } if reason == "no_regional_readback"))
    }
}

// One four-byte period covers both supported layouts, including interleaved
// P010 chroma. Save small irregular islands (letters, borders) verbatim.
const BLOCK: usize = 512;
const MAX_LITERALS: usize = 256 << 10;

#[derive(Default)]
pub(super) struct Surface {
    len: usize,
    blocks: Vec<Option<[u8; 4]>>,
    literals: Vec<u8>,
}

fn append_literal(literals: &mut Vec<u8>, part: &[u8], limit: usize) -> bool {
    if literals.len() + part.len() > limit || literals.try_reserve(part.len()).is_err() {
        return false;
    }
    literals.extend_from_slice(part);
    true
}

impl Surface {
    // Commit after dispatch only. A verified patch also supplies a full
    // picture because every omitted byte matched our previously saved copy.
    fn replace(&mut self, bytes: Option<&[u8]>) {
        self.len = 0;
        self.blocks.clear();
        self.literals.clear();
        let Some(bytes) = bytes else { return };
        let count = bytes.len().div_ceil(BLOCK);
        // A cheap rejection only. A hit here never establishes equality.
        if bytes.is_empty()
            || bytes.chunks(BLOCK).step_by((count / 8).max(1)).all(|part| pattern(part).is_none())
            || self.blocks.try_reserve_exact(count).is_err()
        {
            return;
        }
        let limit = MAX_LITERALS.min(bytes.len() / 8);
        for part in bytes.chunks(BLOCK) {
            let tile = pattern(part);
            if tile.is_none() && !append_literal(&mut self.literals, part, limit) {
                return;
            }
            self.blocks.push(tile);
        }
        // Partial records, including allocation failures, cannot match.
        self.len = bytes.len();
    }

    // Reuse the exact span list that went to the helper. Only changed
    // blocks need pattern detection. Repack literal islands in picture
    // order because an edit can introduce or remove any of them.
    fn patch(&mut self, bytes: &[u8], spans: &[[u32; 2]]) {
        let old_len = std::mem::take(&mut self.len);
        if old_len == 0 || old_len != bytes.len() || spans.is_empty() {
            return;
        }
        for &[lo, hi] in spans {
            let (lo, hi) = (lo as usize, hi as usize);
            if lo >= hi || !lo.is_multiple_of(BLOCK) || (hi != old_len && !hi.is_multiple_of(BLOCK)) {
                return;
            }
            let Some(data) = bytes.get(lo..hi) else { return };
            let Some(tiles) = self.blocks.get_mut(lo / BLOCK..hi.div_ceil(BLOCK)) else { return };
            for (tile, part) in tiles.iter_mut().zip(data.chunks(BLOCK)) {
                *tile = pattern(part);
            }
        }
        self.literals.clear();
        let limit = MAX_LITERALS.min(old_len / 8);
        for (tile, part) in self.blocks.iter().zip(bytes.chunks(BLOCK)) {
            if tile.is_none() && !append_literal(&mut self.literals, part, limit) {
                return;
            }
        }
        self.len = old_len;
    }

    fn complete(&self) -> bool {
        self.len != 0
    }

    fn matching_blocks<'a>(&'a self, bytes: &'a [u8]) -> impl Iterator<Item = bool> + 'a {
        // Only the very last block may be short. Consume each literal even
        // on mismatch so later patch offsets still compare the right bytes.
        let mut literals = self.literals.chunks(BLOCK);
        self.blocks.iter().zip(bytes.chunks(BLOCK)).map(move |(saved, part)| match saved {
            Some(word) => pattern(part) == Some(*word),
            None => literals.next() == Some(part),
        })
    }

    pub(super) fn proves(&self, bytes: &[u8]) -> bool {
        self.complete() && self.len == bytes.len() && self.matching_blocks(bytes).all(|same| same)
    }
}

/// A local write can dirty any part of a slot without changing the helper's
/// predecessor. Never use that slot or the attempted owner for a retry.
#[derive(Default)]
pub(super) struct Owner {
    pub(super) surface: Option<Surface>,
    require_upload: bool,
}

impl Owner {
    pub(super) fn new(pipe_repeat: bool) -> Self {
        Self { surface: pipe_repeat.then(Surface::default), require_upload: false }
    }

    pub(super) fn failed_write(&mut self) {
        self.require_upload = true;
    }

    pub(super) fn changes(&self, prior: &[u8], next: &[u8]) -> Option<patch::Changes> {
        if prior.len() != next.len() {
            return None;
        }
        if let Some(saved) = self.surface.as_ref().filter(|s| s.complete()) {
            if saved.len != next.len() {
                return None;
            }
            // Even a dense refusal is final. A stale caller alias cannot
            // grant a cheaper repeat against a different predecessor.
            return patch::changed_blocks(next, BLOCK, saved.matching_blocks(next));
        }
        if self.require_upload { None } else { patch::compare(prior, next) }
    }

    pub(super) fn uploaded(&mut self, full: Option<&[u8]>) {
        if full.is_some() {
            self.require_upload = false;
        }
        if let Some(saved) = &mut self.surface {
            saved.replace(full);
        }
    }

    pub(super) fn patched(&mut self, bytes: &[u8], spans: &[[u32; 2]]) {
        if let Some(saved) = &mut self.surface {
            saved.patch(bytes, spans);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_control_or_contradictory_transport_disables_automatic_reuse() {
        let refused = serde_json::json!({"status":"refused","reason":"no_regional_readback"});
        let supported = serde_json::json!({"status":"supported"});
        let mut raw = serde_json::json!({
            "repeat_surface":supported, "planar_repeat":supported, "surface_patch":supported,
            "roi":refused, "qp_map":refused, "picture_qp":refused
        });
        let parse = |v| serde_json::from_value::<Capabilities>(v).unwrap();
        assert!(parse(raw.clone()).permits_repeat(true, true));
        assert!(!parse(raw.clone()).permits_repeat(true, false));
        for control in ["roi", "qp_map", "picture_qp", "force_key"] {
            let mut changed = raw.clone();
            changed[control] = supported.clone();
            assert!(!parse(changed).permits_repeat(true, true));
        }
        raw["repeat_surface"] = refused;
        assert!(!parse(raw).permits_repeat(true, true));
    }

    #[test]
    fn a_partial_second_span_keeps_the_dispatched_owner_even_when_the_retry_aliases_the_failed_picture() {
        let mut owner = Owner::new(true);
        let base = vec![16; BLOCK * 32];
        let mut next = base.clone();
        next[1] ^= 1;
        next[BLOCK * 27] ^= 64;
        owner.uploaded(Some(&base));
        let changes = owner.changes(&base, &next).unwrap();
        let mut slot = vec![99; base.len()];
        let result = changes.write(&next, |at, part| {
            if at != 0 {
                slot[at as usize] = part[0];
                return Err(super::super::VideoError::Request("partial write".into()));
            }
            slot[..part.len()].copy_from_slice(part);
            Ok(())
        });
        assert!(result.is_err());
        owner.failed_write();
        assert!(owner.changes(&next, &base).unwrap().spans.is_empty());
        let retry = owner.changes(&next, &next).unwrap();
        let mut received = base.clone();
        retry
            .write(&next, |at, part| {
                let start = at as usize;
                received[start..start + part.len()].copy_from_slice(part);
                Ok(())
            })
            .unwrap();
        assert_ne!(slot, received);
        assert_eq!(received, next);
        owner.patched(&next, &retry.spans);
        assert!(owner.surface.as_ref().unwrap().proves(&next));
        assert!(!owner.changes(&base, &base).unwrap().spans.is_empty());
        let dense = vec![222; base.len()];
        assert!(owner.changes(&dense, &dense).is_none());
    }

    #[test]
    fn sparse_refresh_tracks_moving_literals_and_the_final_chroma_word() {
        let mut owner = Owner::new(true);
        let mut prior = [64, 16, 192, 128].repeat(BLOCK * 12);
        prior.extend([64, 128]);
        prior[BLOCK] ^= 64;
        owner.uploaded(Some(&prior));
        for offset in [BLOCK * 5, BLOCK * 2, BLOCK * 29] {
            let mut next = [64, 16, 192, 128].repeat(BLOCK * 12);
            next.extend([prior[prior.len() - 2] ^ 64, 128]);
            next[offset] ^= 64;
            let changes = owner.changes(&prior, &next).unwrap();
            owner.patched(&next, &changes.spans);
            let saved = owner.surface.as_ref().unwrap();
            assert!(saved.proves(&next));
            assert!(!saved.proves(&prior));
            prior = next;
        }
        // Once the literal budget is exhausted even the previous proof
        // must be gone. Further caller-only patches cannot restore it.
        let mut dense = prior.clone();
        for part in dense[..BLOCK * 8].chunks_mut(BLOCK) {
            part[0] ^= 64;
        }
        let changes = owner.changes(&prior, &dense).unwrap();
        owner.patched(&dense, &changes.spans);
        assert!(!owner.surface.as_ref().unwrap().complete());
        owner.patched(&prior, &changes.spans);
        assert!(!owner.surface.as_ref().unwrap().complete());
    }

    #[test]
    fn unproven_retries_require_a_fresh_surface_after_failure() {
        let mut owner = Owner::default();
        let bytes = vec![16; BLOCK * 16];
        owner.failed_write();
        assert!(owner.changes(&bytes, &bytes).is_none());
        owner.uploaded(None);
        assert!(owner.changes(&bytes, &bytes).is_none());
        owner.uploaded(Some(&bytes));
        assert!(owner.changes(&bytes, &bytes).unwrap().spans.is_empty());
    }

    #[test]
    fn exact_title_survives_new_mappings_but_never_a_pulse_or_partial_record() {
        let mut proof = Surface::default();
        for word in [[16, 16, 16, 16], [64, 16, 192, 128]] {
            let mut title = word.repeat(BLOCK * 8);
            title[BLOCK + 3] ^= 1;
            title.extend([64, 129]);
            proof.replace(Some(&title));
            assert!(proof.proves(&title.clone()));
            for i in [0, BLOCK + 3, 2 * BLOCK - 1, title.len() - 2, title.len() - 1] {
                title[i] ^= 64;
                assert!(!proof.proves(&title));
                title[i] ^= 64;
            }
            let mut dense = title.clone();
            for part in dense[BLOCK..].chunks_mut(BLOCK) {
                part[0] ^= 64;
            }
            proof.replace(Some(&dense));
            assert!(!proof.proves(&title) && !proof.proves(&dense));
            proof.replace(Some(&title));
            proof.replace(None);
            assert!(!proof.proves(&title));
        }
    }
}
