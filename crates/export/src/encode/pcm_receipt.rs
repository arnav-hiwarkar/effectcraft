//! Input coverage for one continuous AAC encoder, in sample frames per channel.
//! A receipt describes a mix and drain, not publication or decoded fidelity.

pub(super) struct Receipt {
    first: i64,
    next: i64,
    blocks: u64,
    hits: u64,
}

impl Receipt {
    pub(super) fn new(first: i64) -> Self {
        Self { first, next: first, blocks: 0, hits: 0 }
    }

    pub(super) fn record(&mut self, start: i64, end: i64, channels: usize, values: usize, hits: usize) -> Result<(), &'static str> {
        if start != self.next
            || end <= start
            || !(1..=2).contains(&channels)
            || usize::try_from(end.abs_diff(start)).ok().and_then(|n| n.checked_mul(channels)) != Some(values)
        {
            return Err("AAC PCM block is discontinuous or has the wrong length");
        }
        self.next = end;
        self.blocks += 1;
        self.hits = self.hits.saturating_add(hits as u64);
        Ok(())
    }

    pub(super) fn verify(&self, samples: u64) -> Result<(u64, u64), &'static str> {
        if self.blocks == 0 || self.next.abs_diff(self.first) != samples {
            return Err("AAC PCM blocks do not cover the selected edit");
        }
        Ok((self.blocks, self.hits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_gaps_overlaps_short_channels_and_incomplete_edits() {
        let mut receipt = Receipt::new(-10);
        receipt.record(-10, 0, 2, 20, 1).unwrap();
        assert!(receipt.record(1, 11, 2, 20, 0).is_err());
        assert!(receipt.record(-1, 9, 2, 20, 0).is_err());
        assert!(receipt.record(0, 10, 2, 19, 0).is_err());
        assert!(receipt.verify(20).is_err());
        receipt.record(0, 10, 2, 20, 2).unwrap();
        assert_eq!(receipt.verify(20), Ok((2, 3)));
        assert!(receipt.verify(19).is_err());
    }

    #[test]
    fn cached_pcm_feeds_one_aac_history_through_a_partial_tail() {
        use craft_audio::aac::{Encoder, EncoderConfig};
        use effectcraft_project::{Comp, ItemKind, LayerSource, Project, build};
        use effectcraft_render::{NoFootage, audio};
        use effectcraft_time::{FrameRate, Tick};

        let mut project = Project::default();
        let base = Comp::new(8, 8, FrameRate::new(25, 1), Tick::from_seconds_f64(1.0));
        let empty = project.add_item("Empty", Default::default(), None, ItemKind::Comp(base.clone().into()));
        let mut leaf = base.clone();
        let mut tone = build::layer(&mut project, &base, "Tone", LayerSource::Comp { item: empty }, (8, 8), None);
        let spec = effectcraft_effects::find("ec.audio.tone").unwrap();
        let fx = effectcraft_effects::instantiate(spec, &mut build::Ids(&mut project.next_id), spec.name, [8.0, 8.0]);
        tone.props.sub_mut("effects").unwrap().children.push(fx.into());
        leaf.layers.push(tone);
        let child = project.add_item("Leaf", Default::default(), None, ItemKind::Comp(leaf.into()));
        let mut root = base.clone();
        for _ in 0..2 {
            root.layers.push(build::layer(&mut project, &base, "Instance", LayerSource::Comp { item: child }, (8, 8), None));
        }
        let comp = project.add_item("Root", Default::default(), None, ItemKind::Comp(root.into()));
        let make = || Encoder::new(EncoderConfig::cbr(48_000, 2, 192_000)).unwrap();
        let mut encoder = make();
        let mut reference = make();
        let mut receipt = Receipt::new(37);
        let mut cursor = 37;
        let mut whole = Vec::new();
        let mut packets = Vec::new();
        for frames in [7, 1017, 1601, 1602, 1] {
            let start = Tick::from_units(cursor, 48_000);
            let (pcm, hits) = audio::mix_comp_cached(&project, &NoFootage, comp, start, frames, 48_000);
            let fresh = audio::mix_comp(&project, &NoFootage, None, comp, start, frames, 48_000);
            assert!(pcm.iter().map(|s| s.to_bits()).eq(fresh.iter().map(|s| s.to_bits())));
            whole.extend(fresh);
            let end = cursor + frames as i64;
            receipt.record(cursor, end, 2, pcm.len(), hits).unwrap();
            packets.extend(super::super::encode_aac(&mut encoder, &pcm, 2));
            cursor = end;
        }
        assert!(whole.iter().any(|&s| s != 0.0));
        assert!(receipt.verify((whole.len() / 2) as u64).unwrap().1 > 0);
        let expected = super::super::encode_aac(&mut reference, &whole, 2);
        assert_eq!(packets, expected);
        assert_eq!(encoder.flush(), reference.flush());
    }
}
