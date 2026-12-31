//! Which Classic 3D planes could keep their effect stack on the GPU, and what that would save.
//!
//! Today a GPU Classic 3D run prepares every plane on the CPU: an effected layer's stack runs
//! through the accelerator (upload, kernels, readback) and the finished buffer is uploaded
//! again into the plane atlas. Keeping the stack resident would hand the atlas the texture
//! directly: one upload and no readback per effected plane, and only the finished frame is
//! read back. This module is the eligibility decision and the transfer accounting for that
//! change; it picks no code path. The census reports the plan so a real project can show
//! whether the eligible share is worth the GPU-walk surgery before anyone builds it.
//!
//! Eligibility mirrors the exclusions such a path needs: a plane with no effects gains
//! nothing, and layer styles, collapsed precomps, per-character 3D text and layers another
//! layer reads as its track matte keep the CPU path because their pixels are consumed there.
//! Facts the census cannot see (styles, per-character text) default to absent, so its
//! eligible count is an upper bound, never a promise.

/// What the planner knows about one prepared plane.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PlaneFacts {
    /// An enabled effect stack runs on this plane.
    pub has_effects: bool,
    pub layer_styles: bool,
    pub collapsed_precomp: bool,
    pub per_character_3d: bool,
    /// Another layer in the run reads this layer's pixels as its track matte.
    pub matte_source: bool,
    /// Pixels in the plane's processed buffer.
    pub pixels: u64,
}

/// Why a plane keeps the CPU-prepared path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CpuReason {
    NoEffects,
    LayerStyles,
    CollapsedPrecomp,
    PerCharacter3d,
    MatteSource,
}

pub(super) fn verdict(facts: &PlaneFacts) -> Result<(), CpuReason> {
    if !facts.has_effects {
        return Err(CpuReason::NoEffects);
    }
    if facts.layer_styles {
        return Err(CpuReason::LayerStyles);
    }
    if facts.collapsed_precomp {
        return Err(CpuReason::CollapsedPrecomp);
    }
    if facts.per_character_3d {
        return Err(CpuReason::PerCharacter3d);
    }
    if facts.matte_source {
        return Err(CpuReason::MatteSource);
    }
    Ok(())
}

/// Transfer accounting for one run, in whole plane buffers. The finished frame's single
/// readback happens either way and is not counted. Byte figures assume the float RGBA
/// buffers the atlas holds today (16 bytes per pixel) and are modelled, not measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Plan {
    pub planes: usize,
    pub resident: usize,
    pub cpu_no_effects: usize,
    pub cpu_excluded: usize,
    /// Uploads/readbacks of plane buffers on the current path.
    pub uploads_now: usize,
    pub readbacks_now: usize,
    /// The same if every eligible plane stayed resident.
    pub uploads_resident: usize,
    pub readbacks_resident: usize,
    /// Modelled bytes of transfer the resident path would not move.
    pub bytes_avoided_modelled: u64,
}

pub(super) fn plan(planes: &[PlaneFacts]) -> Plan {
    let mut p = Plan { planes: planes.len(), ..Plan::default() };
    for facts in planes {
        // Every plane's buffer reaches the atlas once. An effected plane additionally
        // uploads its source and reads its stack's result back before that.
        p.uploads_now += 1 + usize::from(facts.has_effects);
        p.readbacks_now += usize::from(facts.has_effects);
        match verdict(facts) {
            Ok(()) => {
                p.resident += 1;
                // Source upload only; the atlas takes the resident texture.
                p.uploads_resident += 1;
                p.bytes_avoided_modelled = p.bytes_avoided_modelled.saturating_add(facts.pixels.saturating_mul(32));
            }
            Err(CpuReason::NoEffects) => {
                p.cpu_no_effects += 1;
                p.uploads_resident += 1;
            }
            Err(_) => {
                p.cpu_excluded += 1;
                p.uploads_resident += 2;
                p.readbacks_resident += 1;
            }
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effected(pixels: u64) -> PlaneFacts {
        PlaneFacts { has_effects: true, pixels, ..PlaneFacts::default() }
    }

    #[test]
    fn eight_effected_planes_drop_from_sixteen_uploads_and_eight_readbacks() {
        // The shape of the repro that motivates residency: 8 effected planes did
        // 16 uploads and 8 plane readbacks before the finished frame.
        let planes = vec![effected(1600 * 900); 8];
        let p = plan(&planes);
        assert_eq!((p.resident, p.uploads_now, p.readbacks_now), (8, 16, 8));
        assert_eq!((p.uploads_resident, p.readbacks_resident), (8, 0));
        assert!(p.bytes_avoided_modelled > 0);
    }

    #[test]
    fn exclusions_keep_the_cpu_path_and_its_transfers() {
        let planes = [
            PlaneFacts::default(),
            PlaneFacts { layer_styles: true, ..effected(10) },
            PlaneFacts { collapsed_precomp: true, ..effected(10) },
            PlaneFacts { per_character_3d: true, ..effected(10) },
            PlaneFacts { matte_source: true, ..effected(10) },
            effected(10),
        ];
        let p = plan(&planes);
        assert_eq!((p.planes, p.resident, p.cpu_no_effects, p.cpu_excluded), (6, 1, 1, 4));
        // Only the one resident plane saves its readback and atlas re-upload.
        assert_eq!(p.uploads_now - p.uploads_resident, 1);
        assert_eq!(p.readbacks_now - p.readbacks_resident, 1);
    }

    #[test]
    fn a_run_with_no_effects_saves_nothing() {
        let p = plan(&[PlaneFacts { pixels: 100, ..PlaneFacts::default() }; 3]);
        assert_eq!((p.resident, p.bytes_avoided_modelled), (0, 0));
        assert_eq!((p.uploads_now, p.uploads_resident, p.readbacks_now), (3, 3, 0));
    }
}
