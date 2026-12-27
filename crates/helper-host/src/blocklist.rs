//! Effects that keep taking their helper down are turned off.
//!
//! Each time a render through a helper ends with the helper crashing or hanging, the effect is
//! charged; at [`CRASH_LIMIT`] it is blocked: its renders fail at once with a message instead of
//! restarting the helper again. Blocks are kept in `helper_blocklist.txt` in the state folder
//! ([`set_state_dir`]), one effect id per line, so they last across launches until a scan with
//! `retry` ([`clear`]). Named video adapters also get a fresh attempt after an hour.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::client::lock;

/// Crashes after which an effect is blocked.
pub const CRASH_LIMIT: u32 = 3;

const FILE: &str = "helper_blocklist.txt";
/// The most of the block list file read (tens of thousands of effect ids).
const MAX_FILE: u64 = 1 << 20;

const VIDEO_BLOCK: Duration = Duration::from_secs(60 * 60);
const VIDEO_MARK: &str = "# video-until ";

struct Block {
    id: String,
    video: Option<VideoExpiry>,
}

// Only the wall deadline crosses restarts. Within a process neither a clock
// correction nor an additional crash from an in-flight job extends a block.
struct VideoExpiry {
    unix: u64,
    since: Instant,
    remaining: Duration,
}

fn wall_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl VideoExpiry {
    fn new() -> Self {
        Self { unix: wall_seconds().saturating_add(VIDEO_BLOCK.as_secs()), since: Instant::now(), remaining: VIDEO_BLOCK }
    }
}

#[derive(Default)]
struct State {
    dir: Option<PathBuf>,
    crashes: HashMap<String, u32>,
    blocked: Vec<Block>,
    loaded: bool,
    refused: HashMap<u64, (Instant, ProbeFailure)>,
    retry_generation: u64,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Where the block list lives (EffectCraft's settings folder); helpers get it as
/// `EFFECTCRAFT_HELPER_STATE_DIR` for their own records.
pub fn set_state_dir(dir: PathBuf) {
    let mut s = lock(state());
    s.dir = Some(dir);
    s.loaded = false;
}

pub fn state_dir() -> Option<PathBuf> {
    lock(state()).dir.clone()
}

impl State {
    fn restore(&mut self, text: &str, now: Instant, wall: u64) -> bool {
        let mut metadata = None;
        let mut corrected = false;
        for id in text.lines().map(str::trim) {
            if id.is_empty() || id.starts_with('#') {
                metadata = id.strip_prefix(VIDEO_MARK).and_then(|line| line.split_once(' '));
                continue;
            }
            // The comment must name the immediately following id. Deleting
            // a line by hand cannot make a different effect expire.
            let video = metadata.take().and_then(|(deadline, key)| {
                if key != id {
                    return None;
                }
                let unix = deadline.parse::<u64>().ok()?;
                let bounded = unix.min(wall.saturating_add(VIDEO_BLOCK.as_secs()));
                corrected |= bounded != unix;
                Some(VideoExpiry { unix: bounded, since: now, remaining: Duration::from_secs(bounded.saturating_sub(wall)) })
            });
            if !self.blocked.iter().any(|b| b.id == id) {
                self.blocked.push(Block { id: id.to_owned(), video });
            }
        }
        corrected
    }

    fn add_strike(&mut self, id: &str, named_video: bool) -> bool {
        let n = self.crashes.entry(id.to_string()).or_insert(0);
        *n = n.saturating_add(1);
        if *n < CRASH_LIMIT {
            return false;
        }
        self.blocked.push(Block { id: id.to_owned(), video: named_video.then(VideoExpiry::new) });
        true
    }

    fn expire(&mut self, now: Instant) -> bool {
        let before = self.blocked.len();
        self.blocked.retain(|block| {
            if block.video.as_ref().is_some_and(|v| now.saturating_duration_since(v.since) >= v.remaining) {
                self.crashes.remove(&block.id);
                return false;
            }
            true
        });
        before != self.blocked.len()
    }
}

fn load(s: &mut State) {
    let mut corrected = false;
    if !s.loaded {
        s.loaded = true;
        if let Some(text) = s.dir.as_ref().and_then(|d| read_capped(&d.join(FILE))) {
            corrected = s.restore(&text, Instant::now(), wall_seconds());
        }
    }
    if (!s.blocked.is_empty() && s.expire(Instant::now())) || corrected {
        save(s);
    }
}

/// The file's text, at most [`MAX_FILE`] bytes of it.
fn read_capped(path: &Path) -> Option<String> {
    let mut text = String::new();
    std::fs::File::open(path).ok()?.take(MAX_FILE).read_to_string(&mut text).ok()?;
    Some(text)
}

fn contents(s: &State) -> String {
    let mut text = String::from("# Blocked helpers. Delete an id or scan with retry to try again.\n");
    for block in &s.blocked {
        // Older readers still see the original id on its own line.
        if let Some(v) = &block.video {
            text.push_str(&format!("{VIDEO_MARK}{} {}\n", v.unix, block.id));
        }
        text.push_str(&block.id);
        text.push('\n');
    }
    text
}

fn save(s: &State) {
    let Some(dir) = &s.dir else { return };
    let text = contents(s);
    if let Err(e) = std::fs::create_dir_all(dir).and_then(|_| std::fs::write(dir.join(FILE), text)) {
        log::warn!("can't save the helper block list: {e}");
    }
}

pub fn is_blocked(id: &str) -> bool {
    let mut s = lock(state());
    load(&mut s);
    s.blocked.iter().any(|b| b.id == id)
}

/// Upgrade a legacy plain id only when a named adapter identifies it.
pub(crate) fn video_blocked(id: &str) -> bool {
    let mut s = lock(state());
    load(&mut s);
    let Some(block) = s.blocked.iter_mut().find(|b| b.id == id) else { return false };
    if block.video.is_none() {
        block.video = Some(VideoExpiry::new());
        save(&s);
    }
    true
}

/// Charge `id` with a helper crash and return whether it is now blocked.
pub fn note_crash(id: &str) -> bool {
    charge(id, false)
}

pub(crate) fn note_video_crash(id: &str) -> bool {
    charge(id, true)
}

fn charge(id: &str, named_video: bool) -> bool {
    let mut s = lock(state());
    load(&mut s);
    if s.blocked.iter().any(|b| b.id == id) {
        return true;
    }
    if !s.add_strike(id, named_video) {
        return false;
    }
    save(&s);
    true
}

/// The blocked effect and helper ids.
pub fn blocked() -> Vec<String> {
    let mut s = lock(state());
    load(&mut s);
    s.blocked.iter().map(|b| b.id.clone()).collect()
}

// Negative video probe results are short-lived and never written to disk.
// A bridge may report an unavailable session as unsupported. Repeated
// lookups must not extend that refusal indefinitely.
const RETRY_AFTER: Duration = Duration::from_secs(5);
const MAX_REFUSALS: usize = 128;

#[derive(Clone, Copy)]
pub(crate) struct ProbeTicket {
    plan: u64,
    generation: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ProbeFailure {
    Unsupported,
    TimedOut(Duration),
}

// Compare the next pre-reservation budget with time actually spent waiting
// for a reply. Ignore sub-100 ms variation in child launch and file setup.
fn budget_bucket(wait: Duration) -> u128 {
    wait.as_nanos().div_ceil(100_000_000)
}

pub(crate) fn begin_probe(plan: u64, budget: Duration) -> Result<ProbeTicket, ProbeFailure> {
    lock(state()).begin_probe(plan, budget, Instant::now())
}

pub(crate) fn note_timeout(ticket: ProbeTicket, waited: Duration) {
    // An almost exhausted share of startup time says little about a device.
    if waited >= Duration::from_secs(1) {
        lock(state()).remember(ticket, ProbeFailure::TimedOut(waited), Instant::now());
    }
}

pub(crate) fn note_refusal(ticket: ProbeTicket) {
    lock(state()).remember(ticket, ProbeFailure::Unsupported, Instant::now());
}

impl State {
    fn begin_probe(&self, plan: u64, budget: Duration, now: Instant) -> Result<ProbeTicket, ProbeFailure> {
        if let Some(&(at, failure)) = self.refused.get(&plan)
            && now.saturating_duration_since(at) < RETRY_AFTER
        {
            match failure {
                ProbeFailure::TimedOut(waited) if budget_bucket(budget) > budget_bucket(waited) => {}
                _ => return Err(failure),
            }
        }
        Ok(ProbeTicket { plan, generation: self.retry_generation })
    }

    fn remember(&mut self, ticket: ProbeTicket, failure: ProbeFailure, now: Instant) {
        // A late reply from before Retry must not repopulate the cleared cache.
        if self.retry_generation != ticket.generation {
            return;
        }
        self.refused.retain(|_, (at, _)| now.saturating_duration_since(*at) < RETRY_AFTER);
        if let Some((_, previous)) = self.refused.get_mut(&ticket.plan) {
            // A longer budget can retry a timeout and get a clean refusal.
            // Keep the original expiry even when the table is full.
            if matches!(failure, ProbeFailure::Unsupported) {
                *previous = failure;
            }
        } else if self.refused.len() < MAX_REFUSALS {
            self.refused.insert(ticket.plan, (now, failure));
        }
    }
}

/// Forget every block, crash count and cached probe refusal.
pub fn clear() {
    let mut s = lock(state());
    load(&mut s);
    s.blocked.clear();
    s.crashes.clear();
    s.refused.clear();
    s.retry_generation = s.retry_generation.wrapping_add(1);
    save(&s);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_block_expires_with_its_strikes_and_leaves_effects_alone() {
        let mut s = State::default();
        for _ in 0..CRASH_LIMIT {
            s.add_strike("effect", false);
            s.add_strike("gpu", true);
        }
        let now = Instant::now();
        assert!(!s.expire(now));
        assert!(s.expire(now + VIDEO_BLOCK));
        assert!(!s.add_strike("gpu", true));
        assert!(s.blocked.iter().any(|block| block.id == "effect"));
        assert!(!s.blocked.iter().any(|block| block.id == "gpu"));
    }

    #[test]
    fn restart_preserves_the_original_video_deadline_and_caps_clock_rollback() {
        let now = Instant::now();
        let mut s = State::default();
        for _ in 0..CRASH_LIMIT {
            s.add_strike("gpu", true);
        }
        let deadline = s.blocked.first().unwrap().video.as_ref().unwrap().unix;
        let text = contents(&s);
        let mut restarted = State::default();
        restarted.restore(&text, now, deadline - 2);
        assert!(!restarted.expire(now + Duration::from_secs(1)));
        assert!(restarted.expire(now + Duration::from_secs(2)));
        restarted.restore(&text, now, deadline);
        assert!(restarted.expire(now));

        // A wall clock reset must not turn a timed block into a permanent one.
        assert!(restarted.restore(&text, now, 0));
        assert!(restarted.expire(now + VIDEO_BLOCK));
    }

    #[test]
    fn deleted_or_damaged_video_metadata_cannot_expire_the_next_effect() {
        let now = Instant::now();
        let mut s = State::default();
        s.restore("# video-until 1 gpu\neffect\n# video-until invalid other\nother\n", now, 10);
        assert!(!s.expire(now + VIDEO_BLOCK));
        assert!(s.blocked.iter().any(|b| b.id == "effect"));
        assert!(s.blocked.iter().any(|b| b.id == "other"));
    }

    #[test]
    fn unsupported_after_a_longer_retry_outlasts_competing_timeouts_until_original_expiry() {
        let mut s = State::default();
        let start = Instant::now();
        let short = Duration::from_secs(1);
        let longer = Duration::from_secs(2);
        let first = s.begin_probe(7, short, start).unwrap();
        let competing = s.begin_probe(7, longer, start).unwrap();
        s.remember(first, ProbeFailure::TimedOut(short), start);
        assert!(matches!(s.begin_probe(7, short, start), Err(ProbeFailure::TimedOut(_))));
        let retry = s.begin_probe(7, longer, start).unwrap();
        let later = start + RETRY_AFTER / 2;
        s.remember(retry, ProbeFailure::Unsupported, later);
        assert!(matches!(s.begin_probe(7, longer, later), Err(ProbeFailure::Unsupported)));
        s.remember(competing, ProbeFailure::TimedOut(longer), later);
        assert!(matches!(s.begin_probe(7, longer, later), Err(ProbeFailure::Unsupported)));
        assert!(s.begin_probe(8, longer, later).is_ok());
        assert!(s.begin_probe(7, short, start + RETRY_AFTER).is_ok());
    }

    #[test]
    fn a_full_table_can_upgrade_a_timeout_without_displacing_another_plan() {
        let mut s = State::default();
        let now = Instant::now();
        let short = Duration::from_secs(1);
        let longer = Duration::from_secs(2);
        for plan in 0..MAX_REFUSALS as u64 {
            let ticket = s.begin_probe(plan, short, now).unwrap();
            s.remember(ticket, ProbeFailure::TimedOut(short), now);
        }
        let retry = s.begin_probe(0, longer, now).unwrap();
        s.remember(retry, ProbeFailure::Unsupported, now);
        let extra = s.begin_probe(u64::MAX, longer, now).unwrap();
        s.remember(extra, ProbeFailure::Unsupported, now);
        assert!(matches!(s.begin_probe(0, longer, now), Err(ProbeFailure::Unsupported)));
        assert!(s.begin_probe(u64::MAX, longer, now).is_ok());
        for plan in 1..MAX_REFUSALS as u64 {
            assert!(matches!(s.begin_probe(plan, short, now), Err(ProbeFailure::TimedOut(_))));
        }
    }

    #[test]
    fn effects_are_blocked_after_repeated_crashes() {
        let id = "org.test.blocklist-unit";
        for _ in 1..CRASH_LIMIT {
            assert!(!note_crash(id));
        }
        assert!(note_crash(id));
        assert!(is_blocked(id) && blocked().iter().any(|b| b == id));
        // Exercise both kinds of state with the same retry. Separate tests
        // clearing the process-wide block list could race each other.
        let pending = begin_probe(7, Duration::ZERO).unwrap();
        let late = begin_probe(8, Duration::ZERO).unwrap();
        note_refusal(begin_probe(9, Duration::ZERO).unwrap());
        assert!(matches!(begin_probe(9, Duration::ZERO), Err(ProbeFailure::Unsupported)));
        clear();
        note_timeout(late, Duration::from_secs(2));
        assert!(begin_probe(8, Duration::ZERO).is_ok());
        assert!(begin_probe(9, Duration::ZERO).is_ok());
        assert!(!is_blocked(id));
        note_refusal(pending);
        assert!(begin_probe(7, Duration::ZERO).is_ok());
    }
}
