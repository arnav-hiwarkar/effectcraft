//! The first picture of a static suffix is still a real movie input.
//! Every subsequent submission must validate against that exact picture.
use super::{Result, invalid};

#[derive(Clone, Copy, Debug)]
pub(super) struct Tail {
    pub frames: u64,
    pub held: u64,
}

impl Tail {
    pub fn new(frames: u64, held: u64) -> Result<Self> {
        if !(2..=600).contains(&held) || frames < held || frames > u64::from(u32::MAX) {
            return Err(invalid("invalid held movie span"));
        }
        Ok(Self { frames, held })
    }

    pub fn parse(value: &str) -> Result<Self> {
        let malformed = || invalid("expected movie length and held suffix length");
        let (frames, held) = value.split_once(':').ok_or_else(malformed)?;
        Self::new(frames.parse().map_err(|_| malformed())?, held.parse().map_err(|_| malformed())?)
    }

    pub fn inputs(self) -> u64 {
        self.frames - self.held + 1
    }

    // Grant the remaining packets only after the anchor write succeeds.
    pub fn extra_credit(self, ordinal: u64, probe_inputs: u64) -> u64 {
        if ordinal == probe_inputs + self.inputs() { self.held - 1 } else { 0 }
    }

    pub fn verify_only(self, frame: u64) -> Result<bool> {
        if frame >= self.frames {
            return Err(invalid("too many held movie submissions"));
        }
        Ok(frame >= self.inputs())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_intro_reaches_the_writer_and_only_the_final_still_earns_clone_credit() {
        for (frames, held, probes) in [(2, 2, 4), (300, 282, 1), (610, 600, 1), (600, 600, 4)] {
            let plan = Tail::new(frames, held).unwrap();
            let anchor = frames - held;
            let mut credit = 0;
            for frame in 0..frames {
                let verify = plan.verify_only(frame).unwrap();
                assert_eq!(verify, frame > anchor);
                if !verify {
                    credit += 1 + plan.extra_credit(probes + frame + 1, probes);
                }
                if frame < anchor {
                    assert_eq!(credit, frame + 1);
                } else {
                    assert_eq!(credit, frames);
                }
            }
            assert!(plan.verify_only(frames).is_err());
        }
        for bad in ["0:0", "10:1", "6:7", "601:601", "3:2:1", "4294967296:3"] {
            assert!(Tail::parse(bad).is_err());
        }
    }
}
