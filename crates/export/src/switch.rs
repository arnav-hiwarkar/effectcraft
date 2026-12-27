//! One switch for the export engine's exact features.
//!
//! `EFFECTCRAFT_TESSERA=1` turns on every feature listed in [`Exact`]. Each has its own variable
//! too, which wins when it is set: `1` turns that feature on, anything else turns it off. Every one
//! of them is meant to leave the exported file as it would be without it. Features that change the
//! file, the quality or the memory limits are not here and keep their own variables.

/// Features that must not change what is exported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exact {
    /// Equal pictures are drawn once.
    Holds,
    /// Read independent files already encoded in this sequence.
    SequenceRepeats,
    /// Feed unchanged CPU pictures to a fresh rate-controlled AVC stream.
    RevisionInputs,
    /// Only what moves is drawn again, on stacks of still panels.
    CardHolds,
    /// Only the changed cells of a stack of solids are drawn again.
    Tiles,
    /// Draw separated CPU damage footprints independently.
    SplitDamage,
    /// Share CPU pictures whose moving layers are fully covered.
    CoveredHolds,
    /// Fuse pointwise adjustments inside retained damage windows.
    WindowGrades,
    /// Clip CPU artwork to a small output crop before compositing.
    Crop,
    /// A picture covered by a still, opaque layer is drawn once.
    Affine,
    /// Effect settings that do not change are worked out once.
    EffectPlan,
    /// AAC is encoded beside the video.
    ParallelAac,
    /// HEVC and AV1 groups that repeat are written again without encoding them.
    PeriodReplay,
    /// Closed groups that repeat in a movie are read back from the disk cache.
    GroupRepeats,
    /// PNG files that repeat are written again without encoding them.
    PngCycle,
    /// An alpha matte that does not change is encoded once.
    MatteReuse,
    /// A shared VP9 input can replay a stationary colour and coverage pair.
    Vp9Shared,
    /// Repeated ProRes slices share conversion and compression within a picture.
    ProResSlices,
    /// Draw up to four disjoint groups of moving footprints.
    DamageBands,
}

impl Exact {
    fn variable(self) -> &'static str {
        match self {
            Self::Holds => "EFFECTCRAFT_TESSERA_HOLDS",
            Self::SequenceRepeats => "EFFECTCRAFT_TESSERA_SEQUENCE_REPEATS",
            Self::RevisionInputs => "EFFECTCRAFT_TESSERA_REVISION_INPUTS",
            Self::CardHolds => "EFFECTCRAFT_TESSERA_CARD_HOLDS",
            Self::WindowGrades => "EFFECTCRAFT_TESSERA_WINDOW_GRADES",
            Self::CoveredHolds => "EFFECTCRAFT_TESSERA_COVERED_HOLDS",
            Self::SplitDamage => "EFFECTCRAFT_TESSERA_SPLIT_DAMAGE",
            Self::Tiles => "EFFECTCRAFT_TESSERA_TILES",
            Self::Crop => "EFFECTCRAFT_TESSERA_CROP",
            Self::Affine => "EFFECTCRAFT_TESSERA_AFFINE",
            Self::EffectPlan => "EFFECTCRAFT_TESSERA_LICM",
            Self::ParallelAac => "EFFECTCRAFT_PARALLEL_AAC",
            Self::PeriodReplay => "EFFECTCRAFT_PERIOD_REPLAY",
            Self::GroupRepeats => "EFFECTCRAFT_TESSERA_REPEATS",
            Self::PngCycle => "EFFECTCRAFT_PNG_CYCLE",
            Self::MatteReuse => "EFFECTCRAFT_SEQUENCE_MATTE_REUSE",
            Self::Vp9Shared => "EFFECTCRAFT_VP9_SHARED",
            Self::DamageBands => "EFFECTCRAFT_TESSERA_DAMAGE_BANDS",
            Self::ProResSlices => "EFFECTCRAFT_PRORES_SLICES",
        }
    }

    pub fn on(self) -> bool {
        let read = |name| std::env::var_os(name).map(|v| v == "1");
        !cfg!(target_arch = "wasm32") && decide(read(self.variable()), read("EFFECTCRAFT_TESSERA"))
    }

    /// For a part of the feature that relies on nothing but what every export relies on already: on,
    /// unless the feature or all of them are turned off.
    pub fn allowed(self) -> bool {
        let read = |name| std::env::var_os(name).map(|v| v == "1");
        !cfg!(target_arch = "wasm32") && read(self.variable()).or(read("EFFECTCRAFT_TESSERA")).unwrap_or(true)
    }
}

fn decide(own: Option<bool>, all: Option<bool>) -> bool {
    own.or(all).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::decide;

    #[test]
    fn a_features_own_variable_wins_over_the_switch_for_all() {
        assert!(!decide(None, None));
        assert!(decide(None, Some(true)));
        assert!(!decide(Some(false), Some(true)));
        assert!(decide(Some(true), Some(false)));
    }
}
