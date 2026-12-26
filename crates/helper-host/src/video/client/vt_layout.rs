//! Estimate only how many input slots to request. The live open reply
//! always determines the full, disjoint flush reservation before dispatch.
use std::process::Command;

use super::{isolation, layout};

pub(super) enum Depth {
    Fixed(u64),
    Auto,
}

impl Depth {
    pub(super) fn from_command(command: &Command) -> Self {
        let setting = isolation::setting(command, "EFFECTCRAFT_VT_ASYNC_DEPTH");
        match setting.as_deref().and_then(|v| v.to_str()) {
            Some("auto") => Self::Auto,
            Some(v) => Self::Fixed(v.parse().ok().filter(|n| (1..=8).contains(n)).unwrap_or(4)),
            None => Self::Fixed(4),
        }
    }

    pub(super) fn fits_pair(&self, input: u64, output: u64, budget: u64) -> bool {
        // VT acknowledges after copying into its own pool. One transport
        // slot can still feed an encoder with multiple pictures outstanding.
        let delay = match self {
            Self::Fixed(n) => *n,
            Self::Auto => super::pressure::auto_depth(input),
        };
        let (_, end) = layout(0, input, output, 2);
        output.checked_mul(delay + 1).and_then(|tail| end.checked_add(tail)).is_some_and(|size| size <= budget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_k_main10_can_keep_the_entire_drain_by_surrendering_one_input_slot() {
        let input = 7680 * 4320 * 3;
        let output = input / 4;
        let depth = Depth::Fixed(4);
        let budget = 256 << 20;
        assert!(!depth.fits_pair(input, output, budget));
        let (_, single) = layout(0, input, output, 1);
        assert!(single + output * 5 <= budget);
        // A scalar plan with a 20 Mbit/s hard peak can retain both slots.
        assert!(depth.fits_pair(input, 20_000 * 125, budget));
        assert!(depth.fits_pair(input / 4, output / 4, budget));
    }

    #[test]
    fn aligned_pair_includes_the_final_delayed_sample_and_uses_the_child_setting() {
        let input = 130 * 66 * 3;
        let output = 20_001 * 125;
        let (_, end) = layout(0, input, output, 2);
        let mut cmd = Command::new("unused");
        for (setting, delay) in [("1", 1), ("4", 4), ("8", 8), ("auto", 8)] {
            cmd.env("EFFECTCRAFT_VT_ASYNC_DEPTH", setting);
            let depth = Depth::from_command(&cmd);
            let exact = end + (delay + 1) * output;
            assert!(depth.fits_pair(input, output, exact));
            assert!(!depth.fits_pair(input, output, exact - 1));
        }
    }
}
