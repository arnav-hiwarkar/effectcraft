//! Keep only configuration bytes from successful disposable sessions. A
//! compression session with history cannot be a fresh stream's encoder.
use crate::queue::Queue;
use crate::rate::{VtCodec, VtConfig};

#[derive(Default)]
pub struct Probes {
    codecs: Vec<VtCodec>,
    records: Vec<(VtConfig, Vec<u8>)>,
}

impl Probes {
    // Called at most once per codec per hello. The queue policy, rate plan
    // and device are fixed at process startup.
    pub fn verified(&mut self, config: VtConfig, queue: Queue, record: Vec<u8>) {
        self.codecs.push(config.codec);
        if queue.tracks_callbacks() {
            self.records.push((config, record));
        }
    }

    pub fn offered(&self, codec: VtCodec) -> bool {
        self.codecs.contains(&codec)
    }

    // Only the first open following hello can consume a trial. Discard the
    // entire set even on a miss or a subsequent failure to open hardware.
    pub fn open_record(&mut self, config: VtConfig, trial: impl FnOnce() -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
        match self.records.drain(..).find(|(probe, _)| *probe == config) {
            Some((_, record)) => Ok(record),
            None => trial(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rate::{Launch, Target};

    #[test]
    fn only_reuse_a_matching_trial_once_and_keep_surface_offers() {
        let config = Launch::Legacy(None).probe(VtCodec::HevcMain10).unwrap();
        for depth in [Some("legacy"), None, Some("4")] {
            let queue = Queue::parse(depth).unwrap();
            let mut probes = Probes::default();
            for codec in VtCodec::ALL {
                probes.verified(Launch::Legacy(None).probe(codec).unwrap(), queue, vec![codec.depth()]);
            }
            let mut trials = 0;
            let mut trial = || {
                trials += 1;
                Ok(vec![0])
            };
            let record = probes.open_record(config, &mut trial).unwrap();
            assert_eq!(record, if depth != Some("legacy") { vec![config.codec.depth()] } else { vec![0] });
            assert_eq!(probes.open_record(config, trial).unwrap(), vec![0]);
            assert_eq!(trials, if depth != Some("legacy") { 1 } else { 2 });
            assert!(probes.offered(config.codec));
        }
    }

    #[test]
    fn drift_requires_a_new_trial_and_invalidates_the_old_one_even_on_failure() {
        let config = Launch::Legacy(None).probe(VtCodec::Hevc).unwrap();
        for other in [
            VtConfig { codec: VtCodec::HevcMain10, ..config },
            VtConfig { width: 3840, height: 2160, ..config },
            VtConfig { timescale: 30000, frame_duration: 1001, ..config },
            VtConfig { keyframe_interval: 1, ..config },
            VtConfig { target: Target::QualityPermille(800), ..config },
            VtConfig { max_bytes: None, ..config },
            VtConfig { max_frame_qp: Some(26), ..config },
        ] {
            let mut probes = Probes::default();
            probes.verified(config, Queue::parse(Some("8")).unwrap(), vec![1]);
            assert!(probes.open_record(other, || Err("refused".into())).is_err());
            assert!(probes.open_record(config, || Err("no stale record".into())).is_err());
        }
    }
}
