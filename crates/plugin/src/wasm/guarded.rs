//! The guard a compiled WebAssembly engine must pass before it may replace the interpreter.
//!
//! This build has no compiled engine: wasmi stays in charge of every render, and
//! `EFFECTCRAFT_WASM_COMPILED` only records which mode a future engine would run in (see
//! `docs/plugins.md`). What lives here is the policy that engine will be held to, so the
//! decision is reviewed and tested before any compiler dependency is admitted:
//!
//! - `verify` runs both engines on one input snapshot, compares every RGBA float bit, and
//!   returns the interpreter's pixels. It never trusts the compiled result.
//! - `fast` additionally requires an approved module (the caller checks the module digest;
//!   this module only sees the verdict) and a first-frame bit match. Later frames skip the
//!   comparison, so a first match cannot guarantee equivalence on untested inputs.
//! - A compile failure, trap, non-finite output or detected mismatch disables the compiled
//!   path for that load. The interpreter retries from the original input, so a failed
//!   compiled attempt can never reach the frame.

/// Which compiled-engine mode a load asked for. `Off` unless the environment says otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Off,
    Verify,
    Fast,
}

impl Mode {
    pub fn parse(value: Option<&str>) -> Mode {
        match value {
            Some("verify") => Mode::Verify,
            Some("fast") => Mode::Fast,
            _ => Mode::Off,
        }
    }

    pub fn from_env() -> Mode {
        Mode::parse(std::env::var("EFFECTCRAFT_WASM_COMPILED").ok().as_deref())
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Verify => "verify",
            Mode::Fast => "fast",
        }
    }
}

/// Why the compiled path was disabled for a load. Sticky: a later good frame does not revive it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disabled {
    CompileFailed,
    Trapped,
    NonFinite,
    Mismatch(Diff),
    WrongLength { expected: usize, got: usize },
}

/// The first pixel whose bits differ between two frames of the same width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Diff {
    pub index: usize,
    pub x: usize,
    pub y: usize,
    pub channel: usize,
    pub reference_bits: u32,
    pub candidate_bits: u32,
}

/// The first differing channel, comparing float bits so signed zeros and NaN payloads count.
/// `None` also when the frames differ in length; callers check length first.
pub fn first_diff(reference: &[[f32; 4]], candidate: &[[f32; 4]], width: usize) -> Option<Diff> {
    if reference.len() != candidate.len() {
        return None;
    }
    for (index, (r, c)) in reference.iter().zip(candidate).enumerate() {
        for channel in 0..4 {
            if r[channel].to_bits() != c[channel].to_bits() {
                let (x, y) = if width == 0 { (index, 0) } else { (index % width, index / width) };
                return Some(Diff { index, x, y, channel, reference_bits: r[channel].to_bits(), candidate_bits: c[channel].to_bits() });
            }
        }
    }
    None
}

fn all_finite(pixels: &[[f32; 4]]) -> bool {
    pixels.iter().flatten().all(|c| c.is_finite())
}

/// Per-load guard state: mode, approval, sticky disable, and receipt counters.
#[derive(Debug)]
pub struct Guard {
    mode: Mode,
    approved: bool,
    disabled: Option<Disabled>,
    verified_frames: u64,
    fast_frames: u64,
    fallbacks: u64,
}

impl Guard {
    pub fn new(mode: Mode, approved: bool) -> Guard {
        Guard { mode, approved, disabled: None, verified_frames: 0, fast_frames: 0, fallbacks: 0 }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn approved(&self) -> bool {
        self.approved
    }

    pub fn disabled(&self) -> Option<Disabled> {
        self.disabled
    }

    /// Frames compared bit-for-bit and matched, fast frames trusted, and fallbacks.
    pub fn counts(&self) -> (u64, u64, u64) {
        (self.verified_frames, self.fast_frames, self.fallbacks)
    }

    pub fn disable(&mut self, reason: Disabled) {
        if self.disabled.is_none() {
            self.disabled = Some(reason);
        }
    }

    /// Whether the next frame may run compiled at all, and whether it must still be compared.
    fn plan(&self) -> Plan {
        if self.disabled.is_some() {
            return Plan::InterpreterOnly;
        }
        match self.mode {
            Mode::Off => Plan::InterpreterOnly,
            Mode::Verify => Plan::Compare,
            // Fast without approval is not a slower fast path; it is no compiled path.
            Mode::Fast if !self.approved => Plan::InterpreterOnly,
            Mode::Fast if self.verified_frames == 0 => Plan::Compare,
            Mode::Fast => Plan::Fast,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Plan {
    InterpreterOnly,
    Compare,
    Fast,
}

/// Run one frame under the guard. Both closures receive the same untouched input snapshot;
/// `compiled` is not called at all when the plan is interpreter-only. The interpreter's
/// result is returned whenever the frame was compared or the compiled attempt failed.
pub fn run_guarded(
    guard: &mut Guard,
    input: &[[f32; 4]],
    width: usize,
    interpreter: impl FnOnce(&[[f32; 4]]) -> Result<Vec<[f32; 4]>, String>,
    compiled: impl FnOnce(&[[f32; 4]]) -> Result<Vec<[f32; 4]>, String>,
) -> Result<Vec<[f32; 4]>, String> {
    match guard.plan() {
        Plan::InterpreterOnly => interpreter(input),
        Plan::Compare => {
            let reference = interpreter(input)?;
            match compiled(input) {
                Ok(candidate) => match check(&reference, &candidate, width) {
                    Ok(()) => guard.verified_frames += 1,
                    Err(reason) => guard.disable(reason),
                },
                Err(_) => guard.disable(Disabled::Trapped),
            }
            Ok(reference)
        }
        Plan::Fast => match compiled(input) {
            Ok(candidate) if candidate.len() == input.len() && all_finite(&candidate) => {
                guard.fast_frames += 1;
                Ok(candidate)
            }
            Ok(candidate) => {
                let reason =
                    if candidate.len() != input.len() { Disabled::WrongLength { expected: input.len(), got: candidate.len() } } else { Disabled::NonFinite };
                guard.disable(reason);
                guard.fallbacks += 1;
                interpreter(input)
            }
            Err(_) => {
                guard.disable(Disabled::Trapped);
                guard.fallbacks += 1;
                interpreter(input)
            }
        },
    }
}

fn check(reference: &[[f32; 4]], candidate: &[[f32; 4]], width: usize) -> Result<(), Disabled> {
    if candidate.len() != reference.len() {
        return Err(Disabled::WrongLength { expected: reference.len(), got: candidate.len() });
    }
    if !all_finite(candidate) {
        return Err(Disabled::NonFinite);
    }
    match first_diff(reference, candidate, width) {
        Some(diff) => Err(Disabled::Mismatch(diff)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn frame(v: f32) -> Vec<[f32; 4]> {
        vec![[v, -0.0, 0.5, 1.0]; 4]
    }

    #[test]
    fn off_and_unapproved_fast_never_call_the_compiled_engine() {
        for (mode, approved) in [(Mode::Off, true), (Mode::Fast, false)] {
            let mut guard = Guard::new(mode, approved);
            let called = Cell::new(false);
            let out = run_guarded(
                &mut guard,
                &frame(0.25),
                2,
                |i| Ok(i.to_vec()),
                |_| {
                    called.set(true);
                    Ok(frame(9.0))
                },
            )
            .unwrap();
            assert_eq!(out, frame(0.25));
            assert!(!called.get());
            assert_eq!(guard.disabled(), None);
        }
    }

    #[test]
    fn verify_returns_the_interpreter_and_a_late_signed_zero_disables() {
        let mut guard = Guard::new(Mode::Verify, false);
        let out = run_guarded(&mut guard, &frame(0.25), 2, |i| Ok(i.to_vec()), |i| Ok(i.to_vec())).unwrap();
        assert_eq!(out, frame(0.25));
        assert_eq!(guard.verified_frames, 1);
        // Same values, one signed zero flipped: a value comparison would miss it.
        let flipped = |i: &[[f32; 4]]| {
            let mut px = i.to_vec();
            px[3][1] = 0.0;
            Ok(px)
        };
        let out = run_guarded(&mut guard, &frame(0.25), 2, |i| Ok(i.to_vec()), flipped).unwrap();
        assert_eq!(out[3][1].to_bits(), (-0.0f32).to_bits());
        let Some(Disabled::Mismatch(diff)) = guard.disabled() else { panic!("expected a mismatch, got {:?}", guard.disabled()) };
        assert_eq!((diff.x, diff.y, diff.channel), (1, 1, 1));
        // Sticky: the next frame does not try the compiled engine again.
        let called = Cell::new(false);
        run_guarded(
            &mut guard,
            &frame(0.25),
            2,
            |i| Ok(i.to_vec()),
            |_| {
                called.set(true);
                Ok(frame(9.0))
            },
        )
        .unwrap();
        assert!(!called.get());
    }

    #[test]
    fn fast_needs_a_first_match_then_a_trap_falls_back_to_the_original_input() {
        let mut guard = Guard::new(Mode::Fast, true);
        // First frame is compared and the interpreter's pixels are returned.
        let out = run_guarded(&mut guard, &frame(0.25), 2, |i| Ok(i.to_vec()), |_| Ok(frame(0.25))).unwrap();
        assert_eq!(out, frame(0.25));
        // Later frames trust the compiled result without calling the interpreter.
        let interpreted = Cell::new(false);
        let out = run_guarded(
            &mut guard,
            &frame(0.5),
            2,
            |i| {
                interpreted.set(true);
                Ok(i.to_vec())
            },
            |_| Ok(frame(0.75)),
        )
        .unwrap();
        assert_eq!(out, frame(0.75));
        assert!(!interpreted.get());
        // A trap disables the path and retries from the untouched input.
        let out = run_guarded(&mut guard, &frame(0.5), 2, |i| Ok(i.to_vec()), |_| Err("trap".into())).unwrap();
        assert_eq!(out, frame(0.5));
        assert_eq!(guard.disabled(), Some(Disabled::Trapped));
        assert_eq!((guard.fast_frames, guard.fallbacks), (1, 1));
    }

    #[test]
    fn non_finite_and_wrong_length_candidates_disable_without_reaching_the_frame() {
        for candidate in [vec![[f32::NAN, 0.0, 0.0, 1.0]; 4], frame(0.25)[..2].to_vec()] {
            let mut guard = Guard::new(Mode::Verify, false);
            let out = run_guarded(&mut guard, &frame(0.25), 2, |i| Ok(i.to_vec()), |_| Ok(candidate.clone())).unwrap();
            assert_eq!(out, frame(0.25));
            assert!(guard.disabled().is_some());
        }
    }
}
