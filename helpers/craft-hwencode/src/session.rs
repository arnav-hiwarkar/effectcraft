//! One stream per session. Software may take over only before the first
//! submission, since even a failed call may have consumed the input.
use crate::{ActualSettings, Backend, Plan, Refusal, validate_length_prefixed, verify_actual};
use std::collections::BTreeSet;

/// Timestamps are in frame units. Each packet represents one output frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    pub pts: i64,
    pub dts: i64,
    pub key: bool,
}

pub trait Encoder {
    fn open(&mut self, plan: &Plan) -> Result<ActualSettings, Refusal>;
    fn submit(&mut self, frame: &[u8]) -> Result<Vec<Packet>, Refusal>;
    fn flush(&mut self) -> Result<Vec<Packet>, Refusal>;
    fn cancel(&mut self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Negotiating,
    Open,
    Streaming,
    Flushing,
    Closed,
    Failed { reason: Refusal, frames_submitted: u64 },
}

pub struct Session<E: Encoder> {
    encoder: E,
    plan: Plan,
    max_delay: u32,
    state: State,
    frames_submitted: u64,
    packets_received: u64,
    bytes_received: u64,
    // Keep only outstanding timestamps, even on very long exports.
    pending: BTreeSet<i64>,
    reorder: Option<i64>,
    expected_backend: Option<Backend>,
}

impl<E: Encoder> Session<E> {
    pub fn new(encoder: E, plan: Plan, max_delay: u32) -> Self {
        Self {
            encoder,
            plan,
            max_delay,
            state: State::Negotiating,
            frames_submitted: 0,
            packets_received: 0,
            bytes_received: 0,
            pending: BTreeSet::new(),
            reorder: None,
            expected_backend: None,
        }
    }

    /// Pin the negotiated backend: an echo naming another backend is a
    /// settings mismatch, not a silent substitution.
    pub fn expect_backend(mut self, backend: Backend) -> Self {
        self.expected_backend = Some(backend);
        self
    }

    pub fn state(&self) -> &State {
        &self.state
    }
    pub fn frames_submitted(&self) -> u64 {
        self.frames_submitted
    }
    pub fn packets_received(&self) -> u64 {
        self.packets_received
    }
    pub fn bytes_received(&self) -> u64 {
        self.bytes_received
    }

    /// The job's policy must also permit fallback.
    pub fn may_fallback_to_software(&self) -> bool {
        self.frames_submitted == 0 && matches!(self.state, State::Negotiating | State::Failed { .. })
    }

    pub fn open(&mut self) -> Result<ActualSettings, Refusal> {
        if self.state != State::Negotiating {
            return Err(Refusal::InvalidState);
        }
        if self.plan.keyint == 0 {
            return self.fail(Refusal::KeyIntervalUnsupported);
        }
        let actual = match self.encoder.open(&self.plan) {
            Ok(actual) => actual,
            Err(reason) => return self.fail(reason),
        };
        if self.expected_backend.is_some_and(|b| b != actual.backend) {
            return self.fail(Refusal::SettingsMismatch);
        }
        if let Err(reason) = verify_actual(&self.plan, &actual, actual.backend) {
            return self.fail(reason);
        }
        self.state = State::Open;
        Ok(actual)
    }

    pub fn submit(&mut self, frame: &[u8]) -> Result<Vec<Packet>, Refusal> {
        if !matches!(self.state, State::Open | State::Streaming) {
            return Err(Refusal::InvalidState);
        }
        let Ok(pts) = i64::try_from(self.frames_submitted) else {
            return self.fail(Refusal::InvalidPacket);
        };
        self.pending.insert(pts);
        // Bounded by i64::MAX above, leaving room in u64 for this increment.
        self.frames_submitted += 1;
        self.state = State::Streaming;
        let result = self.encoder.submit(frame);
        self.accept(result)
    }

    pub fn flush(&mut self) -> Result<Vec<Packet>, Refusal> {
        if !matches!(self.state, State::Open | State::Streaming) {
            return Err(Refusal::InvalidState);
        }
        self.state = State::Flushing;
        let result = self.encoder.flush();
        let packets = self.accept(result)?;
        if !self.pending.is_empty() {
            return self.fail(Refusal::InvalidPacket);
        }
        self.state = State::Closed;
        Ok(packets)
    }

    pub fn cancel(&mut self) {
        self.encoder.cancel();
        self.pending.clear();
        self.state = State::Closed;
    }

    pub fn on_encoder_error(&mut self, reason: Refusal) {
        if !matches!(self.state, State::Failed { .. } | State::Closed) {
            self.state = State::Failed { reason, frames_submitted: self.frames_submitted };
            self.encoder.cancel();
            self.pending.clear();
        }
    }

    fn fail<T>(&mut self, reason: Refusal) -> Result<T, Refusal> {
        self.on_encoder_error(reason);
        Err(reason)
    }

    fn accept(&mut self, result: Result<Vec<Packet>, Refusal>) -> Result<Vec<Packet>, Refusal> {
        let packets = match result {
            Ok(packets) => packets,
            Err(reason) => return self.fail(reason),
        };
        for packet in &packets {
            if let Err(reason) = self.validate(packet) {
                return self.fail(reason);
            }
        }
        if self.frames_submitted.checked_sub(self.packets_received).is_none_or(|delay| delay > u64::from(self.max_delay) + 1) {
            return self.fail(Refusal::InvalidPacket);
        }
        Ok(packets)
    }

    fn validate(&mut self, packet: &Packet) -> Result<(), Refusal> {
        use Refusal::InvalidPacket;
        validate_length_prefixed(&packet.data)?;
        if !self.pending.remove(&packet.pts) {
            return Err(InvalidPacket);
        }
        // pending contains only nonnegative indexes and open rejected keyint 0.
        if (self.packets_received == 0 || packet.pts % i64::from(self.plan.keyint) == 0) && !packet.key {
            return Err(InvalidPacket);
        }
        let number = i64::try_from(self.packets_received).map_err(|_| InvalidPacket)?;
        let reorder = number.checked_sub(packet.dts).ok_or(InvalidPacket)?;
        if !(0..=i64::from(self.max_delay)).contains(&reorder) || self.reorder.is_some_and(|expected| expected != reorder) {
            return Err(InvalidPacket);
        }
        self.reorder = Some(reorder);
        let len = u64::try_from(packet.data.len()).map_err(|_| InvalidPacket)?;
        self.bytes_received = self.bytes_received.checked_add(len).ok_or(InvalidPacket)?;
        self.packets_received = self.packets_received.checked_add(1).ok_or(InvalidPacket)?;
        Ok(())
    }
}
