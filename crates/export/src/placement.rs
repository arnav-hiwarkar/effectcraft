//! Opt-in Linux experiment for the worker feeding an overlapping movie batch.
//! Keep the render pool unrestricted and leave priority and admission to QoS.
use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
use std::fs;
use std::sync::OnceLock;

fn fast_set(allowed: CpuSet, workers: usize, mut capacity: impl FnMut(usize) -> Option<u32>) -> Option<CpuSet> {
    let mut fast = CpuSet::new();
    let mut peak = 0;
    for cpu in (0..CpuSet::MAX_CPU).filter(|&cpu| allowed.is_set(cpu)) {
        let value = capacity(cpu).filter(|&n| n > 0)?;
        if value > peak {
            fast.clear();
            peak = value;
        }
        if value == peak {
            fast.set(cpu);
        }
    }
    // Never crowd more encode workers onto the fast tier than it can host.
    (fast != allowed && fast.count() as usize >= workers).then_some(fast)
}

// A cooling state is a throttle request, not a temperature. Require positive
// evidence of an idle CPU cooler and decline on incomplete telemetry.
fn cool(root: &std::path::Path) -> Option<bool> {
    let mut seen = false;
    for entry in fs::read_dir(root).ok()? {
        let entry = entry.ok()?;
        if !entry.file_name().to_str()?.starts_with("cooling_device") {
            continue;
        }
        let device = entry.path();
        let kind = fs::read_to_string(device.join("type")).ok()?;
        if kind.trim() == "Processor" || kind.starts_with("cpufreq-") || kind.starts_with("thermal-cpufreq-") {
            seen = true;
            if fs::read_to_string(device.join("cur_state")).ok()?.trim() != "0" {
                return Some(false);
            }
        }
    }
    seen.then_some(true)
}

// Never move a restoration guard to another worker.
pub(super) struct Restore(CpuSet, std::marker::PhantomData<*mut ()>);

impl Drop for Restore {
    fn drop(&mut self) {
        if let Err(error) = sched_setaffinity(None, &self.0) {
            log::warn!("could not restore export worker affinity: {error}");
        } else if sched_getaffinity(None).ok() != Some(self.0) {
            log::warn!("could not verify restored export worker affinity");
        } else {
            log::debug!(target: "effectcraft_feed", "restored");
        }
    }
}

pub(super) fn encode_batch(workers: usize) -> Option<Restore> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("EFFECTCRAFT_FAST_FEED").is_some_and(|v| v == "1")) {
        return None;
    }
    log::debug!(target: "effectcraft_feed", "requested");
    let allowed = sched_getaffinity(None).ok()?;
    let fast = fast_set(allowed, workers, |cpu| fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/cpu_capacity")).ok()?.trim().parse().ok())?;
    if !cool(std::path::Path::new("/sys/class/thermal"))? {
        return None;
    }
    sched_setaffinity(None, &fast).ok()?;
    let restore = Restore(allowed, std::marker::PhantomData);
    // Linux can silently intersect a request with a changed cpuset.
    if sched_getaffinity(None).ok()? != fast {
        return None;
    }
    log::debug!(target: "effectcraft_feed", "applied");
    Some(restore)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respects_sparse_masks_and_rejects_crowding_or_uncertain_topology() {
        let mut allowed = CpuSet::new();
        for cpu in [1, 3, 5, 7] {
            allowed.set(cpu);
        }
        let capacity = |cpu| match cpu {
            1 => Some(400),
            5 => Some(700),
            3 | 7 => Some(1024),
            _ => panic!("outside allocation"),
        };
        let mut expected = CpuSet::new();
        expected.set(3);
        expected.set(7);
        assert_eq!(fast_set(allowed, 2, capacity), Some(expected));
        assert_eq!(fast_set(allowed, 3, capacity), None);
        assert_eq!(fast_set(allowed, 2, |_| Some(800)), None);
        assert_eq!(fast_set(allowed, 2, |cpu| if cpu == 5 { None } else { capacity(cpu) }), None);
        assert_eq!(fast_set(allowed, 2, |cpu| if cpu == 5 { Some(0) } else { capacity(cpu) }), None);
    }

    #[test]
    fn any_active_cpu_cooler_vetoes_placement() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(cool(root.path()), None);
        for index in 0..2 {
            let path = root.path().join(format!("cooling_device{index}"));
            fs::create_dir(&path).unwrap();
            fs::write(path.join("type"), if index == 0 { "Processor\n" } else { "thermal-cpufreq-0\n" }).unwrap();
            assert_eq!(cool(root.path()), None);
            fs::write(path.join("cur_state"), "0\n").unwrap();
        }
        assert_eq!(cool(root.path()), Some(true));
        fs::write(root.path().join("cooling_device1/cur_state"), "1\n").unwrap();
        assert_eq!(cool(root.path()), Some(false));
    }
}
