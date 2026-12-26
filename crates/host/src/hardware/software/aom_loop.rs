//! Explicit realtime-10 loop recipe. A closed seed, then zero or more
//! byte-proven repeats, then at most one continuous fresh tail. Never join
//! a predicted picture from one process to a prefix from another.

mod pictures;

use effectcraft_export::resources::{self, Grant};

use super::*;

const INPUT_BYTES: usize = 24 << 20;
const PACKET_BYTES: usize = 8 << 20;

type Result<T> = std::result::Result<T, ExportError>;
type Encoder<'a> = Box<dyn HardwareJob + 'a>;
type Restart<'a> = Box<dyn FnOnce(u32) -> Result<Encoder<'a>> + Send + 'a>;

pub(super) fn validate(request: Request) -> std::result::Result<(), String> {
    if !(2..=300).contains(&request.keyint) || request.frames / request.keyint < 2 {
        return Err("libaom loop needs at least two complete groups of 2 to 300 pictures".into());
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
    resources::try_acquire(0, bytes, 0)
        .map(Some)
        .ok_or_else(|| HardwareRefusal::Declined("insufficient memory for libaom loop replay".into()))
}

pub(super) fn wrap<'a>(job: Job<'a>, request: Request, program: PathBuf, sha256: [u8; 32], grant: Option<Grant>) -> Encoder<'a> {
    let stop = job.stop;
    let quality = job.quality;
    let config = job.config.clone();
    let description = job.description.clone();
    let restart: Restart<'a> = Box::new(move |frames| {
        let stream = holds::Session::start(Request { frames, ..request }, program, sha256).map_err(Failure::Io)?;
        Ok(Box::new(Job {
            stream,
            config,
            stop,
            description,
            den: i64::from(request.fps_den),
            samples: Samples::new(request.provider),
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
    pictures: pictures::Pictures,
    packets: Vec<HardwarePacket>,
    raw_left: usize,
    coded_left: usize,
}

impl Seed {
    fn new(r: Request) -> Self {
        let target = u64::from(r.target_kbps) * 125 * u64::from(r.keyint) * u64::from(r.fps_den) / u64::from(r.fps_num);
        Self { pictures: pictures::Pictures::default(), packets: Vec::new(), raw_left: INPUT_BYTES, coded_left: target.min(PACKET_BYTES as u64) as usize }
    }

    fn remember(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> bool {
        self.pictures.remember([y, u, v], &mut self.raw_left)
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
            return Err(ExportError::Encode("libaom loop session already ended".into()));
        }
        if self.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
            return Err(ExportError::Cancelled);
        }
        Ok(())
    }

    fn record(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
        self.active.submit(y, u, v)?;
        let last = self.submitted + 1 == self.request.keyint;
        let fresh = if last { self.active.finish()? } else { self.active.take_packets()? };
        if let Some(seed) = &mut self.seed
            && (!seed.remember(y, u, v)
                || !seed.capture(&fresh, self.request.fps_den)
                || (last && seed.packets.len() != self.request.keyint as usize))
        {
            log::debug!(target: "effectcraft_host", "libaom seed outside input, packet or bitrate budget, encoding the rest fresh");
            self.seed = None;
        }
        if last && let Some(seed) = &self.seed {
            let bytes = INPUT_BYTES - seed.raw_left;
            log::debug!(target: "effectcraft_host", "libaom loop admitted {} pictures with {bytes} input proof bytes", seed.packets.len());
        }
        self.ready.extend(fresh);
        Ok(())
    }

    // The caller has not seen any packets for this group. Re-submit its
    // matched prefix to the new process before handing it the changed frame.
    fn start_tail(&mut self, start: u32) -> Result<()> {
        let restart = self.restart.take().ok_or_else(|| ExportError::Encode("libaom tail already started".into()))?;
        self.active = restart(self.request.frames - start)?;
        self.tail_at = Some(start);
        // Drop the compressed seed before rebuilding. Delayed packets can
        // arrive on any later submit or even in finish().
        let mut pictures = self.seed.take().map(|s| s.pictures).unwrap_or_default();
        self.prefix_left = self.submitted - start;
        for i in 0..self.prefix_left {
            self.check()?;
            pictures.with_frame(i as usize, |frame| self.active.submit(&frame.y, &frame.u, &frame.v))?;
            let packets = self.active.take_packets()?;
            self.append(start, packets)?;
        }
        Ok(())
    }

    fn append(&mut self, start: u32, packets: Vec<HardwarePacket>) -> Result<()> {
        for packet in packets.iter().take(self.prefix_left as usize) {
            self.prefix_bytes = self.prefix_bytes.checked_sub(packet.data.len())
                .ok_or_else(|| ExportError::Encode("libaom rebuilt prefix exceeds packet budget".into()))?;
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

    fn matched(&mut self, proof: impl FnOnce(&pictures::Pictures, usize) -> bool) -> Result<bool> {
        let period = self.request.keyint;
        let index = self.submitted % period;
        let start = self.submitted - index;
        let Some(seed) = &self.seed else { return Ok(false) };
        if self.request.frames - start < period || !proof(&seed.pictures, index as usize) {
            return Ok(false);
        }
        if index + 1 == period {
            self.append(start, seed.packets.clone())?;
            self.repeated += period;
        }
        Ok(true)
    }

    fn next(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
        let period = self.request.keyint;
        if self.submitted < period {
            return self.record(y, u, v);
        }
        if self.matched(|pictures, index| pictures.matches(index, [y, u, v]))? {
            return Ok(());
        }
        let start = self.submitted - self.submitted % period;
        if self.tail_at.is_none() {
            self.start_tail(start)?;
        }
        self.active.submit(y, u, v)?;
        let packets = self.active.take_packets()?;
        self.append(self.tail_at.unwrap_or(start), packets)
    }
}

impl HardwareJob for Replay<'_> {
    fn description(&self) -> String {
        self.active.description()
    }

    fn on_hardware(&self) -> bool {
        false
    }

    fn codec_config(&self) -> &[u8] {
        self.active.codec_config()
    }

    fn reorder(&self) -> u32 {
        // The replay recipe accepts only presentation-order AV1 samples.
        0
    }

    fn retains_planar_pair(&self) -> bool {
        true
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
        self.check()?;
        if !self.ready.is_empty() {
            return Err(ExportError::Encode("drain libaom output before submitting more pictures".into()));
        }
        let pixels = (self.request.width * self.request.height) as usize;
        if self.submitted >= self.request.frames || (y.len(), u.len(), v.len()) != (pixels, pixels / 4, pixels / 4) {
            return Err(ExportError::Encode("unexpected libaom loop input".into()));
        }
        if let Err(error) = self.next(y, u, v) {
            // A failed drain or prefix rebuild must not leave a partial
            // batch available through take_packets, even on caller retry.
            self.ended = true;
            self.ready.clear();
            return Err(error);
        }
        self.submitted += 1;
        Ok(())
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
            return Err(ExportError::Encode("libaom loop ended before the requested frame count".into()));
        }
        if let Some(start) = self.tail_at {
            let packets = self.active.finish()?;
            self.append(start, packets)?;
        }
        log::info!(target: "effectcraft_host", "libaom loop replayed {} of {} pictures", self.repeated, self.submitted);
        Ok(std::mem::take(&mut self.ready))
    }

    fn reject(&mut self, why: &str) {
        self.ended = true;
        self.active.reject(why);
    }
}

#[cfg(test)]
mod tests;
