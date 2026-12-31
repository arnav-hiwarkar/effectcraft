//! Executable contract only. ECVTDEC1 returns copied pixels, so it cannot
//! supply these observations. Keep production on the existing path until a
//! physical device demonstrates import, parity and both timeline waits.
use std::num::NonZeroU64 as Id;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Picture {
    source: Id,
    track: Id,
    seek_epoch: Id,
    // Original presentation index, never a fragment-local ordinal.
    ordinal: usize,
    size: [Id; 2],
    ten_bit: bool,
    color_config: Id,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Surface {
    device: Id,
    allocation: Id,
    generation: Id,
    picture: Picture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Point {
    timeline: Id,
    value: Id,
}

#[derive(Clone, Copy)]
struct Observation {
    surface: Surface,
    completed: Point,
}

impl Observation {
    fn covers(self, expected: Surface, target: Point) -> bool {
        self.surface == expected && self.completed.timeline == target.timeline && self.completed.value >= target.value
    }
}

#[derive(Debug, PartialEq)]
enum Fallback {
    Disabled,
    MissingEvidence,
    WrongSurface,
    ProducerPending,
    InvalidRelease,
    Busy,
}

// One slot per retained allocation. A timeout or cancellation after import
// must leave the slot pinned until the consumer actually completes.
struct Slot {
    expected: Surface,
    ready: Point,
    release: Point,
    state: State,
}

#[derive(PartialEq)]
enum State {
    Decoding,
    Reading,
    Retired,
}

impl Slot {
    fn acquire(&mut self, enabled: bool, imported: Option<Observation>) -> Result<(), Fallback> {
        if !enabled {
            return Err(Fallback::Disabled);
        }
        if self.state != State::Decoding {
            return Err(Fallback::Busy);
        }
        let proof = imported.ok_or(Fallback::MissingEvidence)?;
        if proof.surface != self.expected {
            return Err(Fallback::WrongSurface);
        }
        if !proof.covers(self.expected, self.ready) {
            return Err(Fallback::ProducerPending);
        }
        // This slice supports a single ordered timeline per slot. Never
        // accept an already signalled value as proof of a future read.
        if self.release.timeline != self.ready.timeline || self.release.value <= proof.completed.value {
            return Err(Fallback::InvalidRelease);
        }
        self.state = State::Reading;
        Ok(())
    }

    fn retire(&mut self, consumed: Observation) -> bool {
        if self.state != State::Reading || !consumed.covers(self.expected, self.release) {
            return false;
        }
        self.state = State::Retired;
        true
    }
}

fn id(n: u64) -> Id {
    Id::new(n).unwrap()
}

fn fixture() -> (Slot, Observation) {
    let picture = Picture { source: id(1), track: id(2), seek_epoch: id(3), ordinal: 0, size: [id(1920), id(1080)], ten_bit: false, color_config: id(4) };
    let expected = Surface { device: id(5), allocation: id(6), generation: id(7), picture };
    let ready = Point { timeline: id(8), value: id(9) };
    let release = Point { value: id(10), ..ready };
    (Slot { expected, ready, release, state: State::Decoding }, Observation { surface: expected, completed: ready })
}

#[test]
fn off_and_missing_proof_leave_slot_unclaimed() {
    let (mut slot, proof) = fixture();
    assert_eq!(slot.acquire(false, Some(proof)), Err(Fallback::Disabled));
    assert_eq!(slot.acquire(true, None), Err(Fallback::MissingEvidence));
    assert_eq!(slot.acquire(true, Some(proof)), Ok(()));
}

#[test]
fn reject_stale_or_reinterpreted_imports() {
    let (mut slot, proof) = fixture();
    let s = proof.surface;
    let p = s.picture;
    let pictures = [
        Picture { source: id(11), ..p },
        Picture { track: id(11), ..p },
        Picture { seek_epoch: id(11), ..p },
        Picture { ordinal: 1, ..p },
        Picture { size: [id(1280), id(720)], ..p },
        Picture { ten_bit: true, ..p },
        Picture { color_config: id(11), ..p },
    ];
    let surfaces = [Surface { device: id(11), ..s }, Surface { allocation: id(11), ..s }, Surface { generation: id(6), ..s }];
    for surface in surfaces.into_iter().chain(pictures.map(|picture| Surface { picture, ..s })) {
        assert_eq!(slot.acquire(true, Some(Observation { surface, ..proof })), Err(Fallback::WrongSurface));
    }
}

#[test]
fn require_ordered_fences_on_the_reserved_timeline() {
    let (mut slot, proof) = fixture();
    for completed in [Point { value: id(8), ..slot.ready }, Point { timeline: id(11), value: id(99) }] {
        assert_eq!(slot.acquire(true, Some(Observation { completed, ..proof })), Err(Fallback::ProducerPending));
    }
    assert_eq!(slot.acquire(true, Some(Observation { completed: slot.release, ..proof })), Err(Fallback::InvalidRelease));
    slot.release.timeline = id(11);
    assert_eq!(slot.acquire(true, Some(proof)), Err(Fallback::InvalidRelease));
}

#[test]
fn only_matching_consumer_completion_retires_once() {
    let (mut slot, proof) = fixture();
    let done = Observation { completed: slot.release, ..proof };
    assert!(!slot.retire(done));
    slot.acquire(true, Some(proof)).unwrap();
    assert_eq!(slot.acquire(true, Some(proof)), Err(Fallback::Busy));
    assert!(!slot.retire(proof));
    assert!(!slot.retire(Observation { surface: Surface { generation: id(6), ..proof.surface }, ..done }));
    assert!(!slot.retire(Observation { completed: Point { timeline: id(11), ..slot.release }, ..done }));
    assert!(slot.retire(done));
    assert!(!slot.retire(done));
    assert_eq!(slot.acquire(true, Some(proof)), Err(Fallback::Busy));
}
