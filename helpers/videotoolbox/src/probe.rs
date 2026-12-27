//! Keep only configuration bytes from successful disposable sessions. A
//! compression session with history cannot be a fresh stream's encoder.
use crate::queue::Queue;
use crate::rate::{VtCodec, VtConfig};
use std::hash::{DefaultHasher, Hash, Hasher};

/// The registry ID is local to this machine. Keep the machine generation
/// in the host key as well. This fingerprint is a cache tag, not attestation.
pub fn device_id(codec: VtCodec, encoder: &str, registry: i64) -> Option<String> {
    if registry <= 0 || encoder.trim().is_empty() {
        return None;
    }
    let mut identity = DefaultHasher::new();
    (encoder, registry).hash(&mut identity);
    let (family, profile) = codec.names();
    Some(format!("vt1:{family}:{profile}:{}:{:016x}", codec.depth(), identity.finish()))
}

#[derive(Default)]
pub struct Probes {
    // Only an exact launch offers a single profile on an identified encoder.
    pub device: Option<String>,
    codecs: Vec<VtCodec>,
    records: Vec<(VtConfig, Vec<u8>)>,
}

impl Probes {
    pub fn address(&self) -> &str {
        self.device.as_deref().unwrap_or("videotoolbox:0")
    }

    // Called at most once per codec per hello. The queue policy, rate plan
    // and device are fixed at process startup.
    pub fn verified(&mut self, config: VtConfig, queue: Queue, record: Vec<u8>) {
        self.codecs.push(config.codec);
        // Both offline sweep modes bind the actual size, cadence, depth
        // and rate controls at launch. Even the default queue can skip
        // repeating that same disposable IDR on the first exact open.
        if self.device.is_some() || config.prefer_quality() || queue.threshold().is_some() {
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
    fn exact_device_is_scoped_to_observed_encoder_registry_and_output() {
        let codec = VtCodec::Hevc;
        let registry = 1_i64 << 54;
        let id = device_id(codec, "encoder", registry).unwrap();
        for other in [
            device_id(codec, "encoder", registry + 1),
            device_id(codec, "alternate", registry),
            device_id(VtCodec::H264, "encoder", registry),
            device_id(VtCodec::HevcMain10, "encoder", registry),
        ] {
            assert_ne!(other.as_ref(), Some(&id));
        }
        assert!(device_id(codec, " ", registry).is_none());
        assert!(device_id(codec, "encoder", 0).is_none());
        let config = Launch::Legacy(None).probe(codec).unwrap();
        let mut probes = Probes { device: Some(id), ..Probes::default() };
        probes.verified(config, Queue::Legacy, vec![1]);
        assert!(probes.open_record(config, || Err("duplicate probe".into())).is_ok());
        assert!(probes.open_record(config, || Err("fresh trial".into())).is_err());
    }

    #[test]
    fn only_reuse_a_matching_trial_once_and_keep_surface_offers() {
        let config = Launch::Legacy(None).probe(VtCodec::HevcMain10).unwrap();
        for depth in [None, Some("4")] {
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
            assert_eq!(record, if depth.is_some() { vec![config.codec.depth()] } else { vec![0] });
            assert_eq!(probes.open_record(config, trial).unwrap(), vec![0]);
            assert_eq!(trials, if depth.is_some() { 1 } else { 2 });
            assert!(probes.offered(config.codec));
        }
    }

    #[test]
    fn offline_trials_skip_only_the_identical_disposable_encode_on_the_default_queue() {
        let queue = Queue::parse(None).unwrap();
        for codec in VtCodec::ALL {
            let base = Launch::Legacy(None).probe(codec).unwrap();
            let average = VtConfig { max_frame_qp: Some(26), timescale: 30000, frame_duration: 1001, ..base };
            let scalar = VtConfig { target: Target::QualityPermille(825), max_frame_qp: None, quality_first: true, ..average };
            for config in [average, scalar] {
                let mut probes = Probes::default();
                probes.verified(config, queue, vec![codec.depth()]);
                assert_eq!(probes.open_record(config, || Err("duplicate trial".into())), Ok(vec![codec.depth()]));
                assert!(probes.open_record(config, || Err("new session".into())).is_err());
            }
            // A higher resolution at the same average, an equivalent
            // rational with a different timebase, and a different ceiling
            // all require their own probe.
            for other in [
                VtConfig { width: 3840, height: 2160, ..average },
                VtConfig { timescale: 60000, frame_duration: 2002, ..average },
                VtConfig { max_frame_qp: Some(22), ..average },
                VtConfig { codec: if codec == VtCodec::Hevc { VtCodec::HevcMain10 } else { VtCodec::Hevc }, ..average },
                scalar,
            ] {
                let mut probes = Probes::default();
                probes.verified(average, queue, vec![1]);
                assert!(probes.open_record(other, || Err("new trial".into())).is_err());
                assert!(probes.open_record(average, || Err("no stale record".into())).is_err());
            }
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
