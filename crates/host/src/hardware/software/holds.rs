//! Independent fixed-QP IDRs for held artwork and alternating states.
//! Dense changes switch once to a continuous session.
use super::{Failure, HardwarePacket, I420, InputPicture, Limits, Packet, PathBuf, Request, Samples, SharedI420, Stream, Upload, io};
use effectcraft_export::resources::{self, Grant};
use effectcraft_software::{InputView, Install, Picture, encode_pictures};
use std::sync::atomic::{AtomicBool, Ordering};

/// Only held, independent pictures have already passed Annex B conversion.
/// Both kinds go through the exporter's clock, slice and QP checks.
pub(super) enum Batch {
    Encoded(Vec<Packet>),
    Converted(Vec<HardwarePacket>),
}

pub(super) enum Session {
    Pipe { stream: Stream, first: u32, den: u32, reused: u32 },
    Held(Box<Holds>),
}

// Keep the optional second entry within one UHD picture plus a small
// compressed IDR. Charge actual heap capacities before retaining either.
const EXTRA_BYTES: usize = 16 << 20;

struct Entry {
    input: Upload,
    sample: Vec<u8>,
}

struct Alternate {
    entry: Entry,
    // Return the credit only after dropping its picture and sample.
    _grant: Option<Grant>,
}

impl Alternate {
    fn retain(entry: Entry, limit: usize, accounted: bool) -> Option<Self> {
        let raw = match &entry.input {
            Upload::Owned(frame) => [frame.y.capacity(), frame.u.capacity(), frame.v.capacity()],
            // SharedI420 admission requires exact plane capacities.
            Upload::Shared(frame, _) => frame.planes()?.map(<[u8]>::len),
        };
        let bytes = raw.into_iter().try_fold(entry.sample.capacity(), usize::checked_add)?;
        if bytes > limit {
            return None;
        }
        let grant = if accounted { Some(resources::try_acquire(0, bytes, 0)?) } else { None };
        Some(Self { entry, _grant: grant })
    }
}

#[derive(Clone, Copy)]
enum Slot {
    Primary,
    Alternate,
}

pub(super) struct Holds {
    request: Request,
    program: PathBuf,
    pin: [u8; 32],
    next: u32,
    primary: Option<Entry>,
    alternate: Option<Alternate>,
    // Changing the selection never swaps the byte charge to a larger IDR.
    selected: Slot,
    // At most two speculative process starts, then one more per 16 hits.
    // A single repeated picture must not reset the budget for A A B B C C.
    starts_left: u8,
    reused: u32,
    pending: Option<Vec<u8>>,
}

// The scoped writer joins before a held miss returns. Its one picture
// always starts at zero, regardless of the eventual presentation time.
#[derive(Default)]
struct Still<'a>([&'a [u8]; 3]);

impl InputPicture for Still<'_> {
    fn view(&self) -> io::Result<InputView<'_>> {
        Ok(InputView { pts: 0, planes: self.0 })
    }
}

#[derive(Clone, Copy)]
pub(super) enum Input<'a> {
    Planes([&'a [u8]; 3]),
    Shared(&'a SharedI420),
}

impl<'a> Input<'a> {
    fn upload(self, mut slot: I420) -> Upload {
        match self {
            Self::Shared(picture) => Upload::Shared(picture.clone(), 0),
            Self::Planes([y, u, v]) => {
                y.clone_into(&mut slot.y);
                u.clone_into(&mut slot.u);
                v.clone_into(&mut slot.v);
                Upload::Owned(slot)
            }
        }
    }

    fn same_storage(self, previous: &Upload) -> bool {
        matches!((self, previous), (Self::Shared(current), Upload::Shared(old, _)) if current.same_storage(old))
    }

    pub(super) fn planes(self) -> Result<[&'a [u8]; 3], Failure> {
        match self {
            Self::Planes(planes) => Ok(planes),
            Self::Shared(picture) => picture.planes().ok_or_else(|| invalid("missing software encoder input")),
        }
    }

    fn matches(self, previous: &Upload) -> Result<bool, Failure> {
        let planes = self.planes()?;
        Ok(previous.view().map_err(Failure::Io)?.planes == planes)
    }
}

fn invalid(why: &'static str) -> Failure {
    Failure::Io(io::Error::new(io::ErrorKind::InvalidData, why))
}

impl Session {
    pub(super) fn start(request: Request, program: PathBuf, pin: [u8; 32]) -> io::Result<Self> {
        if request.provider.fixed_qp().is_some() {
            return Ok(Self::Held(Box::new(Holds {
                request,
                program,
                pin,
                next: 0,
                primary: None,
                alternate: None,
                selected: Slot::Primary,
                starts_left: 2,
                reused: 0,
                pending: None,
            })));
        }
        Self::pipe(request, program, pin, 0, 0)
    }

    fn pipe(request: Request, program: PathBuf, pin: [u8; 32], first: u32, reused: u32) -> io::Result<Self> {
        let stream = Stream::start(request, program, pin)?;
        Ok(Self::Pipe { stream, first, den: request.fps_den, reused })
    }

    pub(super) fn submit(&mut self, input: Input<'_>, limits: Limits<'_>, samples: &mut Samples) -> Result<(), Failure> {
        limits.check()?;
        if let Self::Held(held) = self {
            let Some(tail) = held.submit_or_tail(input, limits, |cache| cache.encode_one(input, limits, samples))? else { return Ok(()) };
            *self = Self::pipe(tail, held.program.clone(), held.pin, held.next, held.reused).map_err(Failure::Io)?;
        }
        let Self::Pipe { stream, .. } = self else { return Err(invalid("missing HEVC tail session")) };
        stream.queue(limits, |slot| input.upload(slot))
    }

    pub(super) fn drain(&mut self, finish: Option<Limits<'_>>) -> Result<Batch, Failure> {
        match self {
            Self::Held(held) => {
                if let Some(limits) = finish {
                    limits.check()?;
                    if held.next != held.request.frames {
                        return Err(invalid("incomplete held HEVC stream"));
                    }
                }
                held.take().map(Batch::Converted)
            }
            Self::Pipe { stream, first, den, .. } => {
                let mut packets = if let Some(limits) = finish { stream.finish(limits)? } else { stream.ready()? };
                if *first != 0 {
                    // Only fixed-QP all-IDR jobs split. The pipe numbers the
                    // suffix from zero, but the MP4 clock remains continuous.
                    for packet in &mut packets {
                        packet.index += *first;
                        packet.grid_pts = u64::from(packet.index) * u64::from(*den);
                    }
                }
                Ok(Batch::Encoded(packets))
            }
        }
    }

    pub(super) fn reused(&self) -> u32 {
        match self {
            Self::Pipe { reused, .. } => *reused,
            Self::Held(held) => held.reused,
        }
    }

    pub(super) fn cancel(&self) {
        if let Self::Pipe { stream, .. } = self {
            stream.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Holds {
    fn encode_one(&self, input: Input<'_>, limits: Limits<'_>, samples: &mut Samples) -> Result<Vec<u8>, Failure> {
        limits.check()?;
        let one = Request { frames: 1, ..self.request };
        let install = Install { executable: &self.program, expected_sha256: self.pin };
        let never_cancelled = AtomicBool::new(false);
        let planes = input.planes()?;
        let mut idr = None;
        // Only live fixed-QP misses arrive here. Trials with a deadline and
        // continuous tails still use Stream. Keep the packet provisional
        // until the pinned process has drained and exited successfully.
        let result = encode_pictures(
            one,
            install,
            |file| limits.fingerprint(file),
            limits.stop.unwrap_or(&never_cancelled),
            |_, _| Ok(Still(planes)),
            |packet| {
                if packet.index != 0 || packet.picture != Picture::HevcIdr || idr.is_some() {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "expected one independent HEVC picture"));
                }
                idr = Some(packet.bytes);
                Ok(())
            },
        );
        limits.check()?;
        result.map_err(Failure::Io)?;
        let bytes = idr.ok_or_else(|| invalid("missing independent HEVC picture"))?;
        Self::convert_idr(samples, &bytes)
    }

    fn convert_idr(samples: &mut Samples, bytes: &[u8]) -> Result<Vec<u8>, Failure> {
        let (data, key) = samples.convert_hevc(bytes).map_err(|why| Failure::Io(io::Error::new(io::ErrorKind::InvalidData, why)))?;
        if !key {
            return Err(invalid("missing IDR in held HEVC picture"));
        }
        Ok(data)
    }

    fn entry(&self, slot: Slot) -> Option<&Entry> {
        match slot {
            Slot::Primary => self.primary.as_ref(),
            Slot::Alternate => self.alternate.as_ref().map(|a| &a.entry),
        }
    }

    fn lookup(&self, input: Input<'_>) -> Result<Option<Slot>, Failure> {
        let order = match self.selected {
            Slot::Primary => [Slot::Primary, Slot::Alternate],
            Slot::Alternate => [Slot::Alternate, Slot::Primary],
        };
        // A blink can differ in the very last chroma byte. Check both
        // identities before scanning even one full canvas.
        for slot in order {
            if self.entry(slot).is_some_and(|entry| input.same_storage(&entry.input)) {
                return Ok(Some(slot));
            }
        }
        for slot in order {
            if let Some(entry) = self.entry(slot)
                && input.matches(&entry.input)?
            {
                return Ok(Some(slot));
            }
        }
        Ok(None)
    }

    /// A returned request starts on the still-unconsumed input. A single
    /// remaining picture needs the mandatory tail encode, but no asynchronous
    /// coordinator, owned upload or speculative restart credit.
    fn submit_or_tail(
        &mut self,
        input: Input<'_>,
        limits: Limits<'_>,
        mut encode: impl FnMut(&Self) -> Result<Vec<u8>, Failure>,
    ) -> Result<Option<Request>, Failure> {
        if self.submit(input, &mut encode)? {
            return Ok(None);
        }
        // An unsuccessful lookup can have scanned two complete pictures.
        limits.check()?;
        let remaining = self.request.frames - self.next;
        if remaining > 1 {
            return Ok(Some(Request { frames: remaining, ..self.request }));
        }
        let sample = encode(self)?;
        self.pending = Some(sample);
        self.next += 1;
        Ok(None)
    }

    /// False leaves this picture unconsumed for the mandatory tail.
    fn submit(&mut self, input: Input<'_>, encode: impl FnOnce(&Self) -> Result<Vec<u8>, Failure>) -> Result<bool, Failure> {
        self.submit_with(input, encode, |entry| Alternate::retain(entry, EXTRA_BYTES, resources::enabled() || effectcraft_export::credits::enabled()))
    }

    fn submit_with(
        &mut self,
        input: Input<'_>,
        encode: impl FnOnce(&Self) -> Result<Vec<u8>, Failure>,
        retain: impl FnOnce(Entry) -> Option<Alternate>,
    ) -> Result<bool, Failure> {
        if self.pending.is_some() || self.next >= self.request.frames {
            return Err(invalid("out-of-sequence held HEVC submission"));
        }
        let last = self.next + 1 == self.request.frames;
        let data = if let Some(slot) = self.lookup(input)? {
            self.selected = slot;
            self.reused += 1;
            if self.reused.is_multiple_of(16) {
                self.starts_left = (self.starts_left + 1).min(2);
            }
            let entry = match slot {
                Slot::Primary => self.primary.as_mut(),
                Slot::Alternate => self.alternate.as_mut().map(|a| &mut a.entry),
            }
            .ok_or_else(|| invalid("missing held HEVC picture"))?;
            if last {
                let sample = std::mem::take(&mut entry.sample);
                self.primary = None;
                self.alternate = None;
                sample
            } else {
                entry.sample.clone()
            }
        } else {
            // Evict the less recent picture. Keep an already selected
            // alternate in its charged slot, even when a new IDR is larger.
            if last || self.starts_left == 0 {
                self.primary = None;
                self.alternate = None;
                if self.starts_left == 0 {
                    return Ok(false);
                }
            } else if matches!(self.selected, Slot::Primary) {
                self.alternate = None;
                self.alternate = self.primary.take().and_then(retain);
            } else {
                self.primary = None;
            }
            self.selected = Slot::Primary;
            self.starts_left -= 1;
            let sample = encode(self)?;
            if !last {
                self.primary = Some(Entry { input: input.upload(I420::default()), sample: sample.clone() });
            }
            sample
        };
        self.pending = Some(data);
        self.next += 1;
        Ok(true)
    }

    fn take(&mut self) -> Result<Vec<HardwarePacket>, Failure> {
        let Some(data) = self.pending.take() else { return Ok(Vec::new()) };
        let index = self.next - 1;
        // Parameter sets were checked against the trial when this immutable
        // sample entered the cache. Retiming never changes the slice data.
        let at = i64::from(index) * i64::from(self.request.fps_den);
        Ok(vec![HardwarePacket { data, pts: at, dts: at, key: true }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_software::Provider;

    fn held_session() -> Holds {
        let request = Request {
            provider: Provider::KvazaarHevcFixed(20),
            width: 64,
            height: 64,
            fps_num: 30000,
            fps_den: 1001,
            frames: 100,
            target_kbps: 0,
            keyint: 1,
            threads: 2,
        };
        let Session::Held(held) = Session::start(request, PathBuf::new(), [0; 32]).unwrap() else { panic!("expected held pictures") };
        *held
    }

    #[test]
    fn cached_mp4_sample_requires_an_idr_and_the_trial_parameter_sets() {
        // Synthetic NAL headers for the host conversion boundary.
        let unit = |pps: u8, kind: u8| {
            [(35, 1), (32, 2), (33, 3), (34, pps), (kind, 0x80)].into_iter().flat_map(|(ty, payload)| [0, 0, 1, ty << 1, 1, payload]).collect::<Vec<u8>>()
        };
        let mut trial = Samples::new(Provider::KvazaarHevcFixed(20));
        let (expected, _) = trial.convert_hevc(&unit(4, 19)).unwrap();
        assert_eq!(Holds::convert_idr(&mut trial, &unit(4, 19)).unwrap(), expected);
        assert!(Holds::convert_idr(&mut trial, &unit(5, 19)).is_err());
        assert!(Holds::convert_idr(&mut trial, &unit(4, 1)).is_err());
    }

    #[test]
    fn exhausted_credit_streams_only_when_there_is_another_picture_to_overlap() {
        let limits = Limits { stop: None, by: None };
        let c = [128; 1024];
        for frames in [3, 4] {
            let mut held = held_session();
            held.request.frames = frames;
            for level in [32, 80] {
                assert!(held.submit_or_tail(Input::Planes([&[level; 4096], &c, &c]), limits, |_| Ok(vec![level])).unwrap().is_none());
                assert_eq!(held.take().unwrap()[0].data, [level]);
            }
            let mut starts = 0;
            let third = Input::Planes([&[160; 4096], &c, &c]);
            let tail = held
                .submit_or_tail(third, limits, |_| {
                    starts += 1;
                    Ok(vec![160])
                })
                .unwrap();
            assert_eq!((held.starts_left, held.reused), (0, 0));
            assert!(held.primary.is_none() && held.alternate.is_none());
            if frames == 3 {
                assert!(tail.is_none());
                assert_eq!(starts, 1);
                let packet = held.take().unwrap().pop().unwrap();
                assert_eq!(packet.data, [160]);
                assert_eq!(packet.pts, 2 * i64::from(held.request.fps_den));
                assert_eq!(packet.dts, packet.pts);
                assert!(packet.key && held.take().unwrap().is_empty());
            } else {
                assert_eq!(starts, 0);
                assert_eq!(held.next, 2);
                assert_eq!(tail, Some(Request { frames: frames - held.next, ..held.request }));
                assert!(held.take().unwrap().is_empty());
            }
        }
    }

    #[test]
    fn stopped_or_failed_tail_never_commits_the_last_picture() {
        let mut held = held_session();
        held.starts_left = 0;
        held.next = held.request.frames - 1;
        let before = held.next;
        let c = [128; 1024];
        let input = Input::Planes([&[96; 4096], &c, &c]);
        let stop = AtomicBool::new(true);
        let limits = Limits { stop: Some(&stop), by: None };
        assert!(matches!(held.submit_or_tail(input, limits, |_| panic!("cancelled tail")), Err(Failure::Stopped)));
        stop.store(false, Ordering::Relaxed);
        assert!(held.submit_or_tail(input, limits, |_| Err(invalid("failed drain"))).is_err());
        assert_eq!(held.next, before);
        assert!(held.take().unwrap().is_empty());
    }

    #[test]
    fn final_alternate_hit_moves_the_sample_once_and_releases_both_pictures() {
        let mut held = held_session();
        held.request.frames = 3;
        let y = [96; 4096];
        let c = [128; 1024];
        let mut changed = c;
        changed[1023] += 1;
        let a = Input::Planes([&y, &c, &c]);
        let b = Input::Planes([&y, &c, &changed]);
        let retain = |entry| Alternate::retain(entry, EXTRA_BYTES, false);
        for (input, value) in [(a, 1), (b, 2)] {
            assert!(held.submit_with(input, |_| Ok(vec![value]), retain).unwrap());
            held.take().unwrap()[0].data[0] = 0;
        }
        let cached = held.alternate.as_ref().unwrap().entry.sample.as_ptr();
        assert!(held.submit_with(a, |_| panic!("unexpected final encode"), retain).unwrap());
        assert!(held.primary.is_none() && held.alternate.is_none());
        assert!(held.submit(b, |_| panic!("past the end")).is_err());
        let packet = held.take().unwrap().pop().unwrap();
        assert_eq!(packet.data.as_ptr(), cached);
        assert_eq!(packet.data, [1]);
        assert_eq!(packet.pts, 2 * i64::from(held.request.fps_den));
        assert!(held.take().unwrap().is_empty());
    }

    #[test]
    fn final_miss_never_reserves_history_or_overrides_the_restart_limit() {
        let c = [128; 1024];
        let first = Input::Planes([&[32; 4096], &c, &c]);
        let last = Input::Planes([&[80; 4096], &c, &c]);
        for can_start in [false, true] {
            let mut held = held_session();
            held.request.frames = 2;
            assert!(held.submit(first, |_| Ok(vec![1])).unwrap());
            held.take().unwrap();
            held.starts_left = u8::from(can_start);
            let accepted = held.submit_with(
                last,
                |_| {
                    assert!(can_start);
                    Ok(vec![2])
                },
                |_| panic!("no more lookups"),
            );
            assert_eq!(accepted.unwrap(), can_start);
            assert!(held.primary.is_none() && held.alternate.is_none());
            assert_eq!(held.next, 1 + u32::from(can_start));
            assert_eq!(held.take().unwrap().len(), usize::from(can_start));
        }
    }

    #[test]
    fn cancelled_single_picture_never_attempts_to_open_the_program() {
        let held = held_session();
        let c = [128; 1024];
        let input = Input::Planes([&[96; 4096], &c, &c]);
        let mut samples = Samples::new(held.request.provider);
        let stop = AtomicBool::new(true);
        assert!(matches!(held.encode_one(input, Limits { stop: Some(&stop), by: None }, &mut samples), Err(Failure::Stopped)));
    }

    #[test]
    fn exact_holds_advance_the_clock_and_chroma_changes_do_not_hit() {
        let mut held = held_session();
        let request = held.request;
        let mut calls = 0u8;
        let mut encode = |_: &Holds| {
            calls += 1;
            Ok(vec![calls])
        };
        let mut y = [96; 4096];
        let mut u = [128; 1024];
        let mut v = [128; 1024];
        // Two long holds earn additional starts. Change only the last
        // sample of each plane and require a fresh picture each time.
        for index in 0u64..=43 {
            let expected: u8 = match index {
                0..=19 => 1,
                20..=39 => 2,
                40..=42 => 3,
                _ => 4,
            };
            match index {
                20 => u[1023] += 1,
                40 => v[1023] -= 1,
                43 => y[4095] -= 1,
                _ => {}
            }
            assert!(matches!(held.submit(Input::Planes([&y, &u, &v]), &mut encode), Ok(true)));
            let packet = held.take().unwrap().pop().unwrap();
            assert_eq!(packet.data, [expected]);
            let at = (index * u64::from(request.fps_den)) as i64;
            assert_eq!((packet.pts, packet.dts), (at, at));
            assert!(packet.key);
            assert!(held.take().unwrap().is_empty());
        }
        assert_eq!(held.reused, held.next - u32::from(calls));
    }

    #[test]
    fn alternating_last_chroma_byte_reuses_two_independent_idrs_then_rebuilds_a_third_state() {
        let mut held = held_session();
        let mut calls = 0;
        let y = [96; 4096];
        let u = [128; 1024];
        // A and B alternate for long enough to earn a fresh start. After
        // C, the most recently selected A must survive in the extra slot.
        for (index, level) in (0..35).map(|i| 128 + (i % 2) as u8).chain([130, 128, 130]).enumerate() {
            let mut v = [128; 1024];
            v[1023] = level;
            let input = Input::Planes([&y, &u, &v]);
            let accepted = held.submit_with(
                input,
                |_| {
                    calls += 1;
                    Ok(vec![level])
                },
                |entry| Alternate::retain(entry, EXTRA_BYTES, false),
            );
            assert!(accepted.unwrap());
            let mut packet = held.take().unwrap().pop().unwrap();
            let time = index as i64 * i64::from(held.request.fps_den);
            assert_eq!((packet.pts, packet.dts), (time, time));
            assert_eq!(packet.data, [level]);
            assert!(packet.key);
            // Mutating a delivered sample cannot poison a later hit.
            packet.data[0] = 0;
        }
        assert_eq!(calls, 3);
        assert_eq!(held.reused, held.next - calls);
    }

    #[test]
    fn refused_extra_storage_never_loses_the_first_unmatched_picture() {
        let mut held = held_session();
        let c = [128; 1024];
        for level in [32, 80] {
            let y = [level; 4096];
            let input = Input::Planes([&y, &c, &c]);
            // The raw picture fits but there is no room for its MP4 sample.
            assert!(held.submit_with(input, |_| Ok(vec![level]), |entry| Alternate::retain(entry, 6144, false)).unwrap());
            assert!(held.alternate.is_none());
            assert_eq!(held.take().unwrap()[0].data, [level]);
        }
        let input = Input::Planes([&[32; 4096], &c, &c]);
        let before = held.next;
        assert!(!held.submit(input, |_| panic!("exceeded restart budget")).unwrap());
        assert_eq!(held.next, before);
        assert!(held.take().unwrap().is_empty());
    }

    #[test]
    fn short_pairs_switch_to_continuous_encoding_without_consuming_the_next_input() {
        let mut held = held_session();
        let c = [128; 1024];
        for level in [32, 32, 80, 80] {
            assert!(held.submit(Input::Planes([&[level; 4096], &c, &c]), |_| Ok(vec![level])).unwrap());
            assert_eq!(held.take().unwrap()[0].data, [level]);
        }
        let before = held.next;
        let input: [&[u8]; 3] = [&[160; 4096], &c, &c];
        assert!(!held.submit(Input::Planes(input), |_| panic!("extra child")).unwrap());
        assert_eq!(held.next, before);
        assert!(held.primary.is_none() && held.alternate.is_none());
    }
}
