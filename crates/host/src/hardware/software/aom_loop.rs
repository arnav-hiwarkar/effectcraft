//! Pinned realtime-10 AV1 and screen HEVC loop recipes. A closed seed, then zero or more
//! byte-proven repeats, then at most one continuous fresh tail. Never join
//! a predicted picture from one process to a prefix from another.

mod pictures;
mod screen;

use effectcraft_export::resources::{self, Grant};

use super::{
    AtomicBool, ExportError, Failure, HardwareJob, HardwarePacket, HardwareRefusal, I420, Job, Ordering, PathBuf, Provider, Request, Session, SharedI420, holds,
};

const INPUT_BYTES: usize = 24 << 20;
const PACKET_BYTES: usize = 8 << 20;

type Result<T> = std::result::Result<T, ExportError>;
type Encoder<'a> = Box<dyn HardwareJob + 'a>;
type Restart<'a> = Box<dyn FnOnce(u32) -> Result<Encoder<'a>> + Send + 'a>;

pub(super) fn validate(request: Request) -> std::result::Result<(), String> {
    if !(2..=300).contains(&request.keyint) || request.frames / request.keyint < 2 {
        return Err("encoder loop needs at least two complete groups of 2 to 300 pictures".into());
    }
    Ok(())
}

/// Keep the seed and one outgoing packet batch inside the same admission
/// budget as the other encoders. Never wait while holding a session.
pub(super) fn reserve(r: Request) -> std::result::Result<Option<Grant>, HardwareRefusal> {
    if !resources::enabled() && !effectcraft_export::credits::enabled() {
        return Ok(None);
    }
    let raw = u64::from(r.width) * u64::from(r.height) * 3 / 2 * u64::from(r.keyint);
    let bytes = raw.min(INPUT_BYTES as u64) as usize + 2 * PACKET_BYTES;
    resources::try_acquire(0, bytes, 0).map(Some).ok_or_else(|| HardwareRefusal::Declined("insufficient memory for encoder loop replay".into()))
}

pub(super) fn wrap<'a>(job: Job<'a>, request: Request, program: PathBuf, sha256: [u8; 32], grant: Option<Grant>) -> Encoder<'a> {
    let stop = job.stop;
    let quality = job.quality;
    let config = job.config.clone();
    let description = job.description.clone();
    // A process restart cannot change the track's out-of-band hvcC.
    // Keep comparing new parameter sets to the original trial.
    let samples = job.samples.clone();
    let restart: Restart<'a> = Box::new(move |frames| {
        let stream = holds::Session::start(Request { frames, ..request }, program, sha256).map_err(Failure::Io)?;
        Ok(Box::new(Job {
            offline: None,
            stream: Session::Running(stream),
            config,
            stop,
            description,
            den: i64::from(request.fps_den),
            samples,
            groups: None,
            quality,
            probe: None,
            rejected: false,
        }))
    });
    let mut replay = Replay::new(Box::new(job), request, stop, restart);
    replay.grant = grant;
    Box::new(replay)
}

// Adjacent holds share one picture. No digest, scene hint or sampled
// comparison can authorize replay. Storage is private to this export.
struct Seed {
    pictures: Pictures,
    packets: Vec<HardwarePacket>,
    raw_left: usize,
    coded_left: usize,
}

enum Pictures {
    Av1(pictures::Pictures),
    Screens(screen::Screens),
}

fn same(frame: &I420, y: &[u8], u: &[u8], v: &[u8]) -> bool {
    frame.y == y && frame.u == u && frame.v == v
}

impl Pictures {
    fn matches(&mut self, index: usize, [y, u, v]: [&[u8]; 3], owner: Option<&SharedI420>) -> bool {
        match self {
            Self::Screens(screens) => {
                owner.is_some_and(|picture| screens.same_owner(index, picture)) || screens.visit(index, |frame| same(frame, y, u, v)) == Some(true)
            }
            Self::Av1(frames) => frames.matches(index, [y, u, v]),
        }
    }

    fn same_entry(&self, previous: usize, index: usize) -> bool {
        matches!(self, Self::Av1(frames) if frames.same_entry(previous, index))
    }

    fn visit<T>(&mut self, index: usize, consume: impl FnOnce(&I420) -> T) -> Option<T> {
        match self {
            Self::Av1(frames) => {
                let mut result = None;
                frames
                    .with_frame(index, |frame| {
                        result = Some(consume(frame));
                        Ok(())
                    })
                    .ok()?;
                result
            }
            Self::Screens(screens) => screens.visit(index, consume),
        }
    }
}

impl Seed {
    fn new(r: Request) -> Self {
        let target = u64::from(r.target_kbps) * 125 * u64::from(r.keyint) * u64::from(r.fps_den) / u64::from(r.fps_num);
        let pictures = if r.provider == Provider::KvazaarHevcScreen {
            Pictures::Screens(screen::Screens::default())
        } else {
            Pictures::Av1(pictures::Pictures::default())
        };
        Self { pictures, packets: Vec::new(), raw_left: INPUT_BYTES, coded_left: target.min(PACKET_BYTES as u64) as usize }
    }

    fn remember(&mut self, planes: [&[u8]; 3], owner: Option<&SharedI420>) -> bool {
        match &mut self.pictures {
            Pictures::Screens(screens) => screens.remember(planes, owner, &mut self.raw_left),
            Pictures::Av1(frames) => frames.remember(planes, &mut self.raw_left),
        }
    }

    fn capture(&mut self, packets: &[HardwarePacket], den: u32) -> bool {
        for packet in packets {
            let at = self.packets.len() as i64 * i64::from(den);
            if (at == 0 && !packet.key) || packet.pts != at || packet.dts != at || packet.data.is_empty() {
                return false;
            }
            let Some(left) = self.coded_left.checked_sub(packet.data.len()) else { return false };
            self.coded_left = left;
            self.packets.push(packet.clone());
        }
        true
    }
}

struct Replay<'a> {
    active: Encoder<'a>,
    restart: Option<Restart<'a>>,
    request: Request,
    stop: Option<&'a AtomicBool>,
    seed: Option<Seed>,
    submitted: u32,
    grant: Option<Grant>,
    tail_at: Option<u32>,
    prefix_left: u32,
    prefix_bytes: usize,
    ready: Vec<HardwarePacket>,
    repeated: u32,
    ended: bool,
}

impl<'a> Replay<'a> {
    fn new(active: Encoder<'a>, request: Request, stop: Option<&'a AtomicBool>, restart: Restart<'a>) -> Self {
        Self {
            active,
            restart: Some(restart),
            request,
            stop,
            seed: Some(Seed::new(request)),
            submitted: 0,
            grant: None,
            tail_at: None,
            prefix_left: 0,
            prefix_bytes: PACKET_BYTES,
            ready: Vec::new(),
            repeated: 0,
            ended: false,
        }
    }

    fn check(&self) -> Result<()> {
        if self.ended {
            return Err(ExportError::Encode("encoder loop session already ended".into()));
        }
        if self.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err(ExportError::Cancelled);
        }
        Ok(())
    }

    fn send(&mut self, [y, u, v]: [&[u8]; 3], owner: Option<&SharedI420>) -> Result<()> {
        match owner {
            Some(picture) => self.active.submit_shared_i420(picture.clone()),
            None => self.active.submit(y, u, v),
        }
    }

    fn record(&mut self, planes: [&[u8]; 3], owner: Option<&SharedI420>) -> Result<()> {
        self.send(planes, owner)?;
        let last = self.submitted + 1 == self.request.keyint;
        let fresh = if last { self.active.finish()? } else { self.active.take_packets()? };
        if let Some(seed) = &mut self.seed
            && (!seed.remember(planes, owner) || !seed.capture(&fresh, self.request.fps_den) || (last && seed.packets.len() != self.request.keyint as usize))
        {
            log::debug!(target: "effectcraft_host", "loop seed outside input, packet or bitrate budget, encoding the rest fresh");
            self.seed = None;
        }
        if last
            && let Some(seed) = &self.seed
            && matches!(&seed.pictures, Pictures::Av1(_))
        {
            let bytes = INPUT_BYTES - seed.raw_left;
            log::debug!(target: "effectcraft_host", "libaom loop admitted {} pictures with {bytes} input proof bytes", seed.packets.len());
        }
        self.ready.extend(fresh);
        Ok(())
    }

    // The caller has not seen any packets for this group. Re-submit its
    // matched prefix to the new process before handing it the changed frame.
    fn start_tail(&mut self, start: u32) -> Result<()> {
        let restart = self.restart.take().ok_or_else(|| ExportError::Encode("encoder tail already started".into()))?;
        self.active = restart(self.request.frames - start)?;
        self.tail_at = Some(start);
        // Drop the compressed seed before rebuilding. Delayed packets can
        // arrive on any later submit or even in finish().
        let mut pictures = self.seed.take().map(|s| s.pictures);
        self.prefix_left = self.submitted - start;
        for i in 0..self.prefix_left {
            self.check()?;
            pictures
                .as_mut()
                .and_then(|p| p.visit(i as usize, |frame| self.active.submit(&frame.y, &frame.u, &frame.v)))
                .ok_or_else(|| ExportError::Encode("missing loop prefix".into()))??;
            let packets = self.active.take_packets()?;
            self.append(start, packets)?;
        }
        Ok(())
    }

    fn append(&mut self, start: u32, packets: Vec<HardwarePacket>) -> Result<()> {
        for packet in packets.iter().take(self.prefix_left as usize) {
            self.prefix_bytes =
                self.prefix_bytes.checked_sub(packet.data.len()).ok_or_else(|| ExportError::Encode("rebuilt prefix exceeds packet budget".into()))?;
            self.prefix_left -= 1;
        }
        let offset = i64::from(start) * i64::from(self.request.fps_den);
        self.ready.extend(packets.into_iter().map(|mut p| {
            p.pts += offset;
            p.dts += offset;
            p
        }));
        Ok(())
    }

    fn matched(&mut self, proof: impl FnOnce(&mut Pictures, usize) -> bool) -> Result<bool> {
        let period = self.request.keyint;
        let index = self.submitted % period;
        let start = self.submitted - index;
        let Some(seed) = &mut self.seed else { return Ok(false) };
        if self.request.frames - start < period || !proof(&mut seed.pictures, index as usize) {
            return Ok(false);
        }
        if index + 1 == period {
            let packets = seed.packets.clone();
            self.append(start, packets)?;
            self.repeated += period;
        }
        Ok(true)
    }

    fn next(&mut self, planes: [&[u8]; 3], owner: Option<&SharedI420>) -> Result<()> {
        let period = self.request.keyint;
        if self.submitted < period {
            return self.record(planes, owner);
        }
        if self.matched(|pictures, index| pictures.matches(index, planes, owner))? {
            return Ok(());
        }
        let start = self.submitted - self.submitted % period;
        if self.tail_at.is_none() {
            self.start_tail(start)?;
        }
        self.send(planes, owner)?;
        let packets = self.active.take_packets()?;
        self.append(self.tail_at.unwrap_or(start), packets)
    }

    fn submit_input(&mut self, [y, u, v]: [&[u8]; 3], owner: Option<&SharedI420>) -> Result<()> {
        self.check()?;
        if !self.ready.is_empty() {
            return Err(ExportError::Encode("drain encoder output before submitting more pictures".into()));
        }
        let pixels = (self.request.width * self.request.height) as usize;
        if self.submitted >= self.request.frames || (y.len(), u.len(), v.len()) != (pixels, pixels / 4, pixels / 4) {
            return Err(ExportError::Encode("unexpected encoder loop input".into()));
        }
        if let Err(error) = self.next([y, u, v], owner) {
            // A failed drain or prefix rebuild must not leave a partial
            // batch available through take_packets, even on caller retry.
            self.ended = true;
            self.ready.clear();
            return Err(error);
        }
        self.submitted += 1;
        Ok(())
    }
}

impl HardwareJob for Replay<'_> {
    fn description(&self) -> String {
        self.active.description()
    }

    fn on_hardware(&self) -> bool {
        false
    }

    fn no_input_dispatched(&self) -> bool {
        self.submitted == 0 && self.active.no_input_dispatched()
    }

    fn replayed_groups(&self) -> Option<u32> {
        Some(self.repeated / self.request.keyint)
    }

    fn codec_config(&self) -> &[u8] {
        self.active.codec_config()
    }

    fn reorder(&self) -> u32 {
        // The replay recipe accepts only presentation-order samples.
        0
    }

    fn accepts_shared_i420(&self) -> bool {
        self.request.provider == Provider::KvazaarHevcScreen && self.active.accepts_shared_i420()
    }

    fn submit_shared_i420(&mut self, picture: SharedI420) -> Result<()> {
        let planes = picture.planes().ok_or_else(|| ExportError::Encode("missing screen loop input".into()))?;
        self.submit_input(planes, Some(&picture))
    }

    fn retains_planar_pair(&self) -> bool {
        self.request.provider != Provider::KvazaarHevcScreen
    }

    fn repeat_planar(&mut self, source: u64) -> Result<bool> {
        self.check()?;
        let period = self.request.keyint;
        if !self.ready.is_empty()
            || self.submitted < period
            || self.submitted >= self.request.frames
            || source.checked_add(2) != Some(u64::from(self.submitted))
        {
            return Ok(false);
        }
        // The caller proves immutable input identity with this generation.
        // Every accepted input since the seed matched its own phase. Require
        // that phase to have exactly the same stored bytes as today's phase.
        // No packets leave until the last picture proves the complete group.
        let previous = (source % u64::from(period)) as usize;
        if !self.matched(|pictures, index| pictures.same_entry(previous, index))? {
            return Ok(false);
        }
        self.submitted += 1;
        Ok(true)
    }

    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
        self.submit_input([y, u, v], None)
    }

    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>> {
        self.check()?;
        if self.tail_at.is_some() && self.prefix_left == 0 {
            self.grant = None;
        }
        Ok(std::mem::take(&mut self.ready))
    }

    fn finish(&mut self) -> Result<Vec<HardwarePacket>> {
        self.check()?;
        self.ended = true;
        if self.submitted != self.request.frames {
            return Err(ExportError::Encode("encoder loop ended before the requested frame count".into()));
        }
        if let Some(start) = self.tail_at {
            let packets = self.active.finish()?;
            self.append(start, packets)?;
        }
        log::info!(target: "effectcraft_host", "{:?} loop replayed {} of {} pictures", self.request.provider, self.repeated, self.submitted);
        Ok(std::mem::take(&mut self.ready))
    }

    fn reject(&mut self, why: &str) {
        self.ended = true;
        self.active.reject(why);
    }
}

#[cfg(test)]
mod tests;
