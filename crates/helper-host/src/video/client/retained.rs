//! A compact, exact copy of one pipe-ready surface. This lives outside the
//! exchange, so a slot can be recycled while the writer owns the predecessor.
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

impl Surface {
    // Commit only after a successful full submission. A planar or patch
    // operation replaces the source without giving us a full validated copy.
    pub(super) fn replace(&mut self, bytes: Option<&[u8]>) {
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
            if tile.is_none() {
                if self.literals.len() + part.len() > limit || self.literals.try_reserve(part.len()).is_err() {
                    return;
                }
                self.literals.extend_from_slice(part);
            }
            self.blocks.push(tile);
        }
        // Partial records, including allocation failures, cannot match.
        self.len = bytes.len();
    }

    pub(super) fn proves(&self, bytes: &[u8]) -> bool {
        if self.len == 0 || self.len != bytes.len() {
            return false;
        }
        let mut literals = self.literals.as_slice();
        for (saved, part) in self.blocks.iter().zip(bytes.chunks(BLOCK)) {
            if let Some(word) = saved {
                if pattern(part) != Some(*word) {
                    return false;
                }
            } else {
                let Some(rest) = literals.strip_prefix(part) else { return false };
                literals = rest;
            }
        }
        literals.is_empty()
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
