//! Single-picture fixed-QP sessions for held artwork. An input change
//! starts a new IDR. Dense changes switch once to a continuous session.
use super::{Failure, I420, InputPicture, Limits, Packet, PathBuf, Request, SharedI420, Stream, Upload, io};
use effectcraft_software::Picture;
use std::sync::atomic::Ordering;

pub(super) enum Session {
    Pipe { stream: Stream, first: u32, den: u32, reused: u32 },
    Held(Box<Holds>),
}

pub(super) struct Holds {
    request: Request,
    program: PathBuf,
    pin: [u8; 32],
    next: u32,
    previous: Option<(Upload, Vec<u8>)>,
    // At most two speculative process starts, then one more per 16 hits.
    // A single repeated picture must not reset the budget for A A B B C C.
    starts_left: u8,
    reused: u32,
    pending: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Input<'a> {
    Planes([&'a [u8]; 3]),
    Shared(&'a SharedI420),
}

impl Input<'_> {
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

    fn matches(self, previous: &Upload) -> Result<bool, Failure> {
        if let (Self::Shared(current), Upload::Shared(old, _)) = (self, previous)
            && current.same_storage(old)
        {
            return Ok(true);
        }
        let planes = match self {
            Self::Planes(planes) => planes,
            Self::Shared(picture) => picture.planes().ok_or_else(|| invalid("missing held HEVC input"))?,
        };
        Ok(previous.view().map_err(Failure::Io)?.planes == planes)
    }
}

fn invalid(why: &'static str) -> Failure {
    Failure::Io(io::Error::new(io::ErrorKind::InvalidData, why))
}

impl Session {
    pub(super) fn start(request: Request, program: PathBuf, pin: [u8; 32]) -> io::Result<Self> {
        if request.provider.fixed_qp().is_some() {
            return Ok(Self::Held(Box::new(Holds { request, program, pin, next: 0, previous: None, starts_left: 2, reused: 0, pending: false })));
        }
        Self::pipe(request, program, pin, 0, 0)
    }

    fn pipe(request: Request, program: PathBuf, pin: [u8; 32], first: u32, reused: u32) -> io::Result<Self> {
        let stream = Stream::start(request, program, pin)?;
        Ok(Self::Pipe { stream, first, den: request.fps_den, reused })
    }

    pub(super) fn submit(&mut self, input: Input<'_>, limits: Limits<'_>) -> Result<(), Failure> {
        limits.check()?;
        if let Self::Held(held) = self {
            if held.submit(input, |cache| cache.encode_one(input, limits))? {
                return Ok(());
            }
            let tail = Request { frames: held.request.frames - held.next, ..held.request };
            *self = Self::pipe(tail, held.program.clone(), held.pin, held.next, held.reused).map_err(Failure::Io)?;
        }
        let Self::Pipe { stream, .. } = self else { return Err(invalid("missing HEVC tail session")) };
        stream.queue(limits, |slot| input.upload(slot))
    }

    pub(super) fn drain(&mut self, finish: Option<Limits<'_>>) -> Result<Vec<Packet>, Failure> {
        match self {
            Self::Held(held) => {
                if let Some(limits) = finish {
                    limits.check()?;
                    if held.next != held.request.frames {
                        return Err(invalid("incomplete held HEVC stream"));
                    }
                }
                held.take()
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
                Ok(packets)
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
    fn encode_one(&self, input: Input<'_>, limits: Limits<'_>) -> Result<Vec<u8>, Failure> {
        let one = Request { frames: 1, ..self.request };
        let mut stream = Stream::start(one, self.program.clone(), self.pin).map_err(Failure::Io)?;
        stream.queue(limits, |slot| input.upload(slot))?;
        let mut packets = stream.finish(limits)?;
        let packet = packets.pop().filter(|p| p.picture == Picture::HevcIdr && p.index == 0 && packets.is_empty());
        let packet = packet.ok_or_else(|| invalid("expected one independent HEVC picture"))?;
        Ok(packet.bytes)
    }

    /// False leaves this picture unconsumed for the continuous encoder.
    fn submit(&mut self, input: Input<'_>, encode: impl FnOnce(&Self) -> Result<Vec<u8>, Failure>) -> Result<bool, Failure> {
        if self.pending || self.next >= self.request.frames {
            return Err(invalid("out-of-sequence held HEVC submission"));
        }
        if let Some((old, _)) = &self.previous
            && input.matches(old)?
        {
            self.reused += 1;
            if self.reused.is_multiple_of(16) {
                self.starts_left = (self.starts_left + 1).min(2);
            }
        } else {
            self.previous = None;
            if self.starts_left == 0 {
                return Ok(false);
            }
            self.starts_left -= 1;
            let bytes = encode(self)?;
            self.previous = Some((input.upload(I420::default()), bytes));
        }
        self.pending = true;
        self.next += 1;
        Ok(true)
    }

    fn take(&mut self) -> Result<Vec<Packet>, Failure> {
        if !self.pending {
            return Ok(Vec::new());
        }
        let (_, bytes) = self.previous.as_ref().ok_or_else(|| invalid("missing held HEVC picture"))?;
        let index = self.next - 1;
        self.pending = false;
        // Always go through Samples::convert and the outer slice/QP checks,
        // including on a hit. Only the encoded bytes repeat.
        let grid_pts = u64::from(index) * u64::from(self.request.fps_den);
        Ok(vec![Packet { index, grid_pts, picture: Picture::HevcIdr, bytes: bytes.clone() }])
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
            assert_eq!(packet.bytes, [expected]);
            assert_eq!(packet.grid_pts, index * u64::from(request.fps_den));
            assert!(held.take().unwrap().is_empty());
        }
        assert_eq!(held.reused, held.next - u32::from(calls));
    }

    #[test]
    fn short_pairs_switch_to_continuous_encoding_without_consuming_the_next_input() {
        let mut held = held_session();
        let c = [128; 1024];
        for level in [32, 32, 80, 80] {
            assert!(held.submit(Input::Planes([&[level; 4096], &c, &c]), |_| Ok(vec![level])).unwrap());
            assert_eq!(held.take().unwrap()[0].bytes, [level]);
        }
        let before = held.next;
        let input: [&[u8]; 3] = [&[160; 4096], &c, &c];
        assert!(!held.submit(Input::Planes(input), |_| panic!("extra child")).unwrap());
        assert_eq!(held.next, before);
        assert!(held.previous.is_none());
    }
}
