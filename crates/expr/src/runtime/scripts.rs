//! Parsed scripts (including errors) belong to exactly one Boa context.

use std::collections::HashMap;
use std::rc::Rc;

use boa_engine::Script;

const MAX_SCRIPTS: usize = 4096;

// Successive frames often request the same sources in the same order. Evicting
// in insertion order can turn a single overflow into a miss on every request.
// Spread victims across that order. An odd step visits every power-of-two slot.
const STEP: usize = (MAX_SCRIPTS / 2 + MAX_SCRIPTS / 8) | 1;
const _: () = assert!(MAX_SCRIPTS.is_power_of_two());

struct Slot {
    source: Rc<str>,
    parsed: Result<Script, String>,
    visited: bool,
}

#[derive(Default)]
pub(super) struct Scripts {
    index: HashMap<Rc<str>, usize>,
    slots: Vec<Slot>,
    hand: usize,
}

impl Scripts {
    pub(super) fn get_or_insert_with(&mut self, text: &str, compile: impl FnOnce() -> Result<Script, String>) -> Result<Script, String> {
        if let Some(&i) = self.index.get(text) {
            let slot = &mut self.slots[i];
            slot.visited = true;
            return slot.parsed.clone();
        }

        let parsed = compile();
        let source = Rc::<str>::from(text);
        let slot = Slot { source: Rc::clone(&source), parsed: parsed.clone(), visited: false };
        let i = if self.slots.len() < MAX_SCRIPTS {
            self.slots.push(slot);
            self.slots.len() - 1
        } else {
            let i = self.victim();
            self.index.remove(&self.slots[i].source);
            self.slots[i] = slot;
            i
        };
        self.index.insert(source, i);
        parsed
    }

    fn victim(&mut self) -> usize {
        // Only reuse earns a second chance. Each skipped slot consumes a hit,
        // so even an entirely hot table yields a victim within one extra lap.
        loop {
            let i = self.hand;
            self.hand = (i + STEP) % MAX_SCRIPTS;
            if !std::mem::take(&mut self.slots[i].visited) {
                return i;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_SCRIPTS, Scripts};

    // Exercise the real replacement path with distinctive parse failures, so
    // a stale index returns the wrong answer without compiling thousands of scripts.
    fn missed(scripts: &mut Scripts, text: &str) -> bool {
        let mut miss = false;
        let result = scripts.get_or_insert_with(text, || {
            miss = true;
            Err(text.to_owned())
        });
        assert_eq!(result.err().as_deref(), Some(text));
        miss
    }

    #[test]
    fn repeated_frame_just_over_capacity_keeps_most_scripts() {
        let mut scripts = Scripts::default();
        let frame: Vec<_> = (0..=MAX_SCRIPTS).map(|i| format!("value + {i}")).collect();
        let mut pass = || frame.iter().filter(|text| missed(&mut scripts, text)).count();
        let cold = pass();
        for _ in 0..8 {
            assert!(pass() < cold / 10);
        }
        assert_eq!(scripts.index.len(), scripts.slots.len());
        assert!(scripts.slots.len() < frame.len());
    }

    #[test]
    fn edited_and_reverted_scripts_use_current_inputs_after_a_full_hot_sweep() -> Result<(), String> {
        use super::super::{Begin, Out, Resp, Run, Runtime};

        let mut rt = Runtime::new()?;
        let value = Resp::Num(1.0);
        let input = |time| Begin {
            time,
            value: &value,
            comp: 1,
            layer: 1,
            path: "transform/rotation",
            uid: 1,
            index: 1.0,
            frame_duration: 1.0 / 30.0,
            text_sel: [1.0, 1.0],
            selector: [100.0; 3],
            evaluation: time,
        };
        let valid = "time * 2";
        let invalid = "var a = 1;\nvar b = ;\na";
        for time in [1.0, 2.0] {
            assert!(matches!(rt.run(valid, &input(time)), Run::Done(Ok(Out::Num(x))) if x == time * 2.0));
            assert!(rt.script(invalid).is_err());
        }
        for i in 2..MAX_SCRIPTS {
            let text = format!("unused_{i}");
            assert!(missed(&mut rt.scripts, &text));
            assert!(!missed(&mut rt.scripts, &text));
        }

        // Every resident has been used. Admission must still terminate, and
        // the original text must work with a new time even if it was evicted.
        assert!(matches!(rt.run("time * 3", &input(3.0)), Run::Done(Ok(Out::Num(x))) if x == 9.0));
        assert!(rt.script(invalid).is_err());
        assert!(matches!(rt.run(valid, &input(4.0)), Run::Done(Ok(Out::Num(x))) if x == 8.0));
        Ok(())
    }

    #[test]
    fn one_off_sources_do_not_displace_a_reused_script() {
        let mut scripts = Scripts::default();
        let hot = "time * 2";
        assert!(missed(&mut scripts, hot));
        for i in 0..2 * MAX_SCRIPTS {
            assert!(!missed(&mut scripts, hot));
            assert!(missed(&mut scripts, &format!("time + {i}")));
        }
        assert!(!missed(&mut scripts, hot));
        assert!(missed(&mut scripts, "time + 0"));
    }
}
