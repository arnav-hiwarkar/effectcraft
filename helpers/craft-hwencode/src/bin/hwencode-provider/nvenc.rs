//! One variable per matched contrast. Only coded slice lengths are evidence.
//! Neither an option echo nor a successful process exit establishes an effect.
use std::ffi::OsStr;
use std::process::Command;

use craft_hwencode::Codec;
use serde_json::{Value, json};

use super::encoder::Rate;
use super::{Open, Result, invalid};

pub(super) const CUT: usize = 6;
const PREFIX: usize = 3;
// Keep enough headroom for pipelining in the eight-picture delivery window.
// A one-picture response alone cannot substantiate this request.
const DEPTH: usize = 2;
pub(super) type Trace = [usize; CUT + 1];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Trial {
    Off,
    Control,
    Lookahead,
    Lookahead3,
    TemporalLookahead,
    Spatial,
    Temporal,
}

impl Trial {
    pub fn parse(value: Option<&OsStr>, api: &str, rate: Rate, reorder: bool) -> Result<Self> {
        if api != "nvenc" || value.is_none() {
            return Ok(Self::Off);
        }
        if !matches!(rate, Rate::Vbr) || reorder {
            return Err(invalid("NVENC trials require VBR without B pictures"));
        }
        match value.and_then(OsStr::to_str) {
            Some("control") => Ok(Self::Control),
            Some("lookahead") => Ok(Self::Lookahead),
            Some("lookahead3") => Ok(Self::Lookahead3),
            Some("temporal-lookahead") => Ok(Self::TemporalLookahead),
            Some("spatial") => Ok(Self::Spatial),
            Some("temporal") => Ok(Self::Temporal),
            Some("roi") => Err(invalid("NVENC ROI requires per-picture maps and regional QP verification")),
            Some("split") => Err(invalid("cannot verify split encoding with a single-slice provider")),
            _ => Err(invalid("unexpected NVENC trial selection")),
        }
    }

    pub fn depth(self) -> usize {
        match self {
            Self::Lookahead | Self::TemporalLookahead => DEPTH,
            Self::Lookahead3 => 3,
            _ => 0,
        }
    }

    // Leave one earlier, unaffected packet even at depth three. The
    // comparison arms use the same input prefix as the retained session.
    pub fn prefix(self) -> usize {
        PREFIX.max(self.depth() + 1)
    }

    pub fn apply(self, command: &mut Command, codec: Codec, experiment: Self) -> &mut Command {
        // Identical queuing, preset, GOP and scene policy in both arms.
        // Leave room for lookahead plus pipeline latency within DELAY.
        let delay = if experiment == Self::Lookahead3 { "8" } else { "7" };
        command.args(["-gpu", "0", "-forced-idr", "1", "-preset", "p4", "-delay", delay, "-surfaces", "12", "-no-scenecut", "1"]);
        command.arg("-rc-lookahead").arg(self.depth().to_string());
        command.args(["-spatial-aq", if self == Self::Spatial { "1" } else { "0" }]);
        command.args(["-temporal-aq", if matches!(self, Self::Temporal | Self::TemporalLookahead) { "1" } else { "0" }]);
        if codec == Codec::Hevc {
            command.args(["-split_encode_mode", "disabled"]);
        }
        command
    }

    // The opening probe checks through CUT. The remaining probe pictures
    // follow that IDR's GOP clock until the forced IDR at movie zero. Never
    // let an early reset move the origin of subsequent scheduled cuts.
    pub fn check_delayed_idr(self, index: u64, preroll: u64, interval: u64, key: bool) -> Result<()> {
        if self != Self::Off {
            let origin = if index < preroll { CUT as u64 } else { preroll };
            let offset = index.checked_sub(origin).ok_or_else(|| invalid("invalid delayed NVENC picture"))?;
            if key != offset.is_multiple_of(interval) {
                return Err(invalid("NVENC trial IDR schedule changed after the probe"));
            }
        }
        Ok(())
    }

    // Run disposable sessions sequentially before starting the retained one.
    // Both controls must repeat. Require a response to *future* complexity
    // on identical earlier pictures for lookahead, only in the tuned arm.
    pub fn reference(self, mut run: impl FnMut(Self, bool) -> Result<Trace>) -> Result<Trace> {
        // For the joint treatment isolate lookahead against AQ alone.
        // Separately remove AQ while holding lookahead fixed.
        let baseline = if self == Self::TemporalLookahead { Self::Temporal } else { Self::Control };
        let control = run(baseline, false)?;
        // Interleave the arms so a change after the first pair of opens
        // cannot masquerade as a repeatable difference.
        let tuned = run(self, false)?;
        // Equal traces are already disqualifying. Avoid a third full
        // encoder launch on a silent no-op, even for a 4K Main10 job.
        if control == tuned {
            return Err(invalid("no observable NVENC trial effect"));
        }
        if run(baseline, false)? != control {
            return Err(invalid("unstable NVENC control probe"));
        }
        if self == Self::TemporalLookahead {
            let without_aq = run(Self::Lookahead, false)?;
            if without_aq == tuned || run(Self::Lookahead, false)? != without_aq {
                return Err(invalid("missing or unstable temporal AQ response with lookahead"));
            }
        }
        if self.depth() > 0 {
            let a = run(baseline, true)?;
            let b = run(self, true)?;
            // A one-picture response is insufficient. An even earlier
            // response could be a deeper preset or unrelated noise.
            let prefix = self.prefix();
            let boundary = prefix - self.depth();
            if a[..prefix] != control[..prefix] || b[..boundary] != tuned[..boundary] || b[boundary] == tuned[boundary] {
                return Err(invalid("NVENC lookahead did not isolate a future-frame effect"));
            }
            if run(baseline, true)? != a || run(self, true)? != b {
                return Err(invalid("unstable NVENC alternate probe"));
            }
        }
        Ok(tuned)
    }

    pub fn receipt(self) -> Option<Value> {
        let requested = match self {
            Self::Control => "control",
            Self::Lookahead => "lookahead",
            Self::Lookahead3 => "lookahead3",
            Self::TemporalLookahead => "temporal-lookahead",
            Self::Spatial => "spatial",
            Self::Temporal => "temporal",
            Self::Off => return None,
        };
        Some(json!({
            "requested": requested,
            "requested_lookahead": self.depth(),
            "probe_sessions": match self {
                Self::Control => 1,
                Self::Lookahead | Self::Lookahead3 => 8,
                Self::TemporalLookahead => 10,
                _ => 4,
            },
            "evidence": match self {
                Self::Control => "control_only",
                Self::TemporalLookahead => "independent_aq_and_future_slice_changes",
                _ => "repeatable_slice_length_change",
            },
            "observed_future_distance": (self.depth() > 0).then_some(self.depth()),
            "driver_readback": false,
            "quality_verified": false
        }))
    }
}

// Stationary fine detail next to a moving edge. Perturb only the future
// suffix, keeping the shared prefix bit identical. Reuse the live
// picture and leave its neutral chroma and P010 low bytes untouched.
pub(super) fn paint(bytes: &mut [u8], p: &Open, frame: usize, alternate: bool, prefix: usize) {
    let step = p.sample_bytes() as usize;
    let width = p.width as usize;
    let half = width / 2;
    let stride = width * step;
    let y = &mut bytes[..stride * p.height as usize];
    // The pipe writer returns the same buffer, unchanged, after each
    // submission. Calls are consecutive from zero within one session.
    let fill = |row: &mut [u8], code| {
        if step == 1 {
            row.fill(code);
        } else {
            for word in row.as_chunks_mut::<2>().0.iter_mut() {
                word[1] = code;
            }
        }
    };
    if frame == 0 {
        for (row, line) in y.chunks_exact_mut(stride).enumerate() {
            let (texture, background) = line.split_at_mut(half * step);
            for (x, value) in texture.iter_mut().skip(step - 1).step_by(step).enumerate() {
                *value = 32 + (((x * 37) ^ (row * 73) ^ (x * row)) % 192) as u8;
            }
            fill(background, 48);
        }
    } else if alternate && frame >= prefix {
        if frame == prefix {
            fill(y, 96);
        }
    } else {
        let phase = frame % 8;
        let delta = width / 32;
        let (start, end, code) = if phase == 0 { (0, 7, 48) } else { (phase - 1, phase, 210) };
        let span = (half + start * delta) * step..(half + end * delta) * step;
        for line in y.chunks_exact_mut(stride) {
            fill(&mut line[span.clone()], code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::picture::Picture;

    #[test]
    fn refuses_ambiguous_or_unobservable_trials_without_changing_other_providers() {
        for name in ["", "spatial,temporal", "split", "roi", "auto"] {
            assert!(Trial::parse(Some(name.as_ref()), "nvenc", Rate::Vbr, false).is_err());
        }
        let value = Some(OsStr::new("temporal"));
        assert!(Trial::parse(value, "nvenc", Rate::Cbr, false).is_err());
        assert!(Trial::parse(value, "nvenc", Rate::Vbr, true).is_err());
        assert_eq!(Trial::parse(value, "qsv", Rate::Cbr, true).unwrap(), Trial::Off);
        assert_eq!(Trial::parse(None, "nvenc", Rate::Vbr, true).unwrap(), Trial::Off);
    }

    #[test]
    fn matched_arms_change_only_the_requested_encoder_option() {
        for codec in [Codec::H264, Codec::Hevc] {
            let args = |trial: Trial| {
                let mut cmd = Command::new("ffmpeg");
                trial.apply(&mut cmd, codec, trial);
                cmd.get_args().map(|a| a.to_owned()).collect::<Vec<_>>()
            };
            let control = args(Trial::Control);
            for (name, option) in [("lookahead", "-rc-lookahead"), ("spatial", "-spatial-aq"), ("temporal", "-temporal-aq")] {
                let trial = Trial::parse(Some(name.as_ref()), "nvenc", Rate::Vbr, false).unwrap();
                let tuned = args(trial);
                assert_eq!(tuned.len(), control.len());
                let changes: Vec<_> = control.iter().zip(&tuned).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| &control[i - 1]).collect();
                assert_eq!(changes, [OsStr::new(option)]);
            }
        }
    }

    #[test]
    fn repeated_control_rejects_noise_and_silent_ignore() {
        let flat = [100; CUT + 1];
        for mode in [Trial::Spatial, Trial::Temporal, Trial::Lookahead] {
            assert!(mode.reference(|_, _| Ok(flat)).is_err());
            let mut count = 0;
            assert!(
                mode.reference(|_, _| {
                    count += 1;
                    Ok([count; CUT + 1])
                })
                .is_err()
            );
            assert!(mode.reference(|_, _| Err(invalid("lost probe"))).is_err());
        }
        let changed = [101; CUT + 1];
        for mode in [Trial::Spatial, Trial::Temporal] {
            let observed = mode.reference(|arm, _| Ok(if arm == mode { changed } else { flat })).unwrap();
            assert_eq!(observed, changed);
        }
    }

    #[test]
    fn lookahead_requires_a_future_effect_unique_to_the_treatment() {
        let run = |control_sensitive, lead: usize| {
            Trial::Lookahead.reference(|arm, alternate| {
                let tuned = arm == Trial::Lookahead;
                let mut lengths = [100 + usize::from(tuned); CUT + 1];
                if alternate {
                    lengths[PREFIX] += 7;
                    if tuned {
                        lengths[PREFIX - lead] += 1;
                    } else if control_sensitive {
                        lengths[PREFIX - 1] += 1;
                    }
                }
                Ok(lengths)
            })
        };
        assert!(run(false, 0).is_err());
        assert!(run(false, DEPTH - 1).is_err());
        assert!(run(true, DEPTH).is_err());
        assert!(run(false, DEPTH + 1).is_err());
        assert!(run(false, DEPTH).is_ok());
    }

    #[test]
    fn joint_trial_rejects_each_silent_knob_and_the_wrong_future_distance() {
        let run = |mode: Trial, aq: bool, lead: usize| {
            let mut sessions = 0;
            let observed = mode.reference(|arm, alternate| {
                sessions += 1;
                let temporal = aq && matches!(arm, Trial::Temporal | Trial::TemporalLookahead);
                let mut sizes = [100 + usize::from(temporal) + arm.depth(); CUT + 1];
                if alternate && arm.depth() > 0 {
                    sizes[mode.prefix() - lead] += 10;
                }
                Ok(sizes)
            });
            if observed.is_ok() {
                assert_eq!(mode.receipt().unwrap()["probe_sessions"], sessions + 1);
            }
            observed
        };
        assert!(run(Trial::TemporalLookahead, false, DEPTH).is_err());
        assert!(run(Trial::TemporalLookahead, true, 0).is_err());
        assert!(run(Trial::TemporalLookahead, true, DEPTH).is_ok());
        assert!(run(Trial::Lookahead3, false, DEPTH).is_err());
        assert!(run(Trial::Lookahead3, false, 3).is_ok());
    }

    #[test]
    fn alternate_control_and_treatment_must_both_repeat() {
        for noisy in [Trial::Control, Trial::Lookahead] {
            let mut seen = false;
            let result = Trial::Lookahead.reference(|arm, alternate| {
                let tuned = arm == Trial::Lookahead;
                let mut lengths = [100 + usize::from(tuned); CUT + 1];
                if alternate {
                    lengths[PREFIX - DEPTH] += usize::from(tuned);
                    if arm == noisy && std::mem::replace(&mut seen, true) {
                        lengths[PREFIX] += 1;
                    }
                }
                Ok(lengths)
            });
            assert!(result.is_err());
        }
    }

    #[test]
    fn nvenc_trial_rejects_late_resets_and_missing_cuts_even_on_drain() {
        let start = CUT as u64 + 1 + crate::provider::DELAY;
        for trial in [Trial::Control, Trial::Spatial, Trial::Temporal, Trial::Lookahead, Trial::Lookahead3, Trial::TemporalLookahead] {
            for interval in [7, 8, 30] {
                let check = |index, key| trial.check_delayed_idr(index, start, interval, key);
                // Short GOPs require a natural IDR even in the discarded suffix.
                for index in CUT as u64 + 1..start {
                    let due = index == CUT as u64 + interval;
                    assert!(check(index, due).is_ok());
                    assert!(check(index, !due).is_err());
                }
                for frame in 0..=2 * interval + 1 {
                    let due = frame % interval == 0;
                    assert!(check(start + frame, due).is_ok());
                    assert!(check(start + frame, !due).is_err());
                }
            }
        }
        // Ordinary zero-B encoders may insert scene cuts.
        assert!(Trial::Off.check_delayed_idr(start + 1, start, 30, true).is_ok());
    }

    #[test]
    fn future_contrast_preserves_the_prefix_and_the_input_layout() {
        for depth in [8, 10] {
            let plan: Open = serde_json::from_value(json!({
                "job":1,"device":"nvenc","codec":"hevc","profile":if depth == 8 {"main"} else {"main10"},
                "bit_depth":depth,"width":158,"height":128,"rate":[30,1],"bitrate_kbps":1000,"keyint":30,
                "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},"slots":[]
            }))
            .unwrap();
            let black = Picture::black(&plan).bytes;
            let mut a = black.clone();
            let mut b = black.clone();
            for i in 0..=CUT + crate::provider::DELAY as usize {
                paint(&mut a, &plan, i, false, PREFIX);
                paint(&mut b, &plan, i, true, PREFIX);
                assert_eq!(a == b, i < PREFIX);
                for (frame, alternate) in [(&a, false), (&b, true)] {
                    let y_len = frame.len() * 2 / 3;
                    assert_eq!(frame[y_len..], black[y_len..]);
                    let step = plan.sample_bytes() as usize;
                    let width = plan.width as usize;
                    let edge = width / 2 + i % 8 * (width / 32);
                    for (row, line) in frame[..y_len].chunks_exact(width * step).enumerate() {
                        let luma = |x: usize| line[(x + 1) * step - 1];
                        if alternate && i >= PREFIX {
                            assert!((0..width).all(|x| luma(x) == 96));
                        } else {
                            assert!((0..width / 2).all(|x| luma(x) == 32 + (((x * 37) ^ (row * 73) ^ (x * row)) % 192) as u8));
                            assert!((width / 2..edge).all(|x| luma(x) == 210));
                            assert!((edge..width).all(|x| luma(x) == 48));
                        }
                    }
                    if depth == 10 {
                        assert!(frame.iter().step_by(2).all(|v| v & 63 == 0));
                    }
                }
            }
            // A fully flat alternate suffix and a moving suffix must
            // both reset to the very same first picture in the next arm.
            let mut fresh = black;
            paint(&mut fresh, &plan, 0, false, PREFIX);
            paint(&mut a, &plan, 0, true, PREFIX);
            paint(&mut b, &plan, 0, false, PREFIX);
            assert_eq!(fresh, a);
            assert_eq!(fresh, b);
        }
    }
}
