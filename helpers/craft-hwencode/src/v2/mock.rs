//! Deterministic fault harness. Packets are synthetic records and must
//! never be muxed as codec samples. No driver, subprocess or timer runs.
use std::collections::VecDeque;

use super::{
    ActualSettings, Backend, Credits, DeviceCaps, EncodeSession, HwEncode, Layout, Opened, Packet, Plan, ProbeRequest, ProbeResponse, ProbeResult, Refusal,
    Slot, VIDEO_VERSION,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    ProbeCrash,
    ProbeFrameFailed,
    SessionLimit,
    Crash(u64),
    Hang(u64),
    GarbagePacket(u64),
    BadOffset(u64),
}

pub struct MockEncoder {
    device: DeviceCaps,
    pub delay: u32,
    pub fault: Option<Fault>,
}

impl MockEncoder {
    pub fn new(device: DeviceCaps) -> Result<Self, Refusal> {
        if device.backend != Backend::Mock {
            return Err(Refusal::NoDevice);
        }
        Ok(Self { device, delay: 0, fault: None })
    }

    fn try_probe(&self, request: &ProbeRequest) -> Result<Opened, Refusal> {
        request.check(&self.device, env!("CARGO_PKG_VERSION"))?;
        let (opened, mut session) = self.open(&request.plan)?;
        // Export faults apply only to the real session. Exercise the same
        // packet parser on a damaged probe sample for ProbeFrameFailed.
        session.fault = (self.fault == Some(Fault::ProbeFrameFailed)).then_some(Fault::GarbagePacket(0));
        let (layout, size) = Layout::packed(&request.plan)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|_| Refusal::ProbeFrameFailed)?;
        bytes.resize(size, 0);
        session.submit(Slot { token: 0, frame: 0, layout, bytes: &bytes })?;
        let samples = session.flush().map_err(|_| Refusal::ProbeFrameFailed)?;
        if !matches!(samples.as_slice(), [p] if p.key && p.pts == 0 && p.dts == 0) {
            return Err(Refusal::ProbeFrameFailed);
        }
        session.close()?;
        Ok(opened)
    }
}

impl HwEncode for MockEncoder {
    type Session = MockSession;

    fn probe(&self, request: &ProbeRequest) -> Result<ProbeResponse, Refusal> {
        if self.fault == Some(Fault::ProbeCrash) {
            return Err(Refusal::ProbeCrashed);
        }
        let result = match self.try_probe(request) {
            Ok(opened) => ProbeResult::Accepted { key: request.key.clone(), opened: Box::new(opened) },
            Err(reason) => ProbeResult::Refused { reason },
        };
        Ok(ProbeResponse { version: VIDEO_VERSION, id: request.id, result })
    }

    fn open(&self, plan: &Plan) -> Result<(Opened, MockSession), Refusal> {
        self.device.check(plan)?;
        Layout::packed(plan)?;
        if self.fault == Some(Fault::SessionLimit) {
            return Err(Refusal::SessionLimit);
        }
        let actual = ActualSettings {
            plan: plan.clone(),
            vendor_preset: format!("mock-{:?}", plan.quality),
            vendor_rate: format!("mock-{:?}", plan.rate_control),
            approximate: false,
        };
        let opened = Opened { actual, codec_config: b"MOCK".to_vec(), delay: self.delay, reorder: 0 };
        opened.check(plan)?;
        let session =
            MockSession { plan: plan.clone(), fault: self.fault, delay: self.delay as usize, submitted: 0, pending: VecDeque::new(), state: State::Open };
        Ok((opened, session))
    }
}

#[derive(PartialEq)]
enum State {
    Open,
    Drained,
    Cancelled,
    Failed,
}

pub struct MockSession {
    plan: Plan,
    fault: Option<Fault>,
    delay: usize,
    submitted: u64,
    pending: VecDeque<Packet>,
    state: State,
}

impl MockSession {
    fn sample(&self, mut slot: Slot<'_>) -> Result<Packet, Refusal> {
        let frame = slot.frame;
        if frame != self.submitted || self.pending.len() >= self.delay + 8 {
            return Err(Refusal::InvalidState);
        }
        match self.fault {
            Some(Fault::Crash(i)) if i == frame => return Err(Refusal::HelperCrashed),
            Some(Fault::Hang(i)) if i == frame => return Err(Refusal::Timeout),
            Some(Fault::BadOffset(i)) if i == frame => slot.layout.uv.offset = u64::MAX,
            _ => {}
        }
        let (y, uv) = slot.planes(&self.plan)?;
        let pts = i64::try_from(frame).ok().and_then(|i| i.checked_mul(i64::from(self.plan.rate[1]))).ok_or(Refusal::InvalidPacket)?;
        let mut bytes = b"MOCK".to_vec();
        bytes.extend_from_slice(&pts.to_be_bytes());
        // Snapshot input before returning credit. The caller may immediately
        // overwrite both planes even while output is delayed.
        bytes.extend_from_slice(&y[..2]);
        bytes.extend_from_slice(&uv[..2]);
        if self.fault == Some(Fault::GarbagePacket(frame)) {
            bytes.clear();
        }
        Ok(Packet { pts, dts: pts, key: frame.is_multiple_of(u64::from(self.plan.keyint)), bytes })
    }

    fn take(&mut self, hold: usize) -> Result<Vec<Packet>, Refusal> {
        if self.state != State::Open {
            return Err(Refusal::InvalidState);
        }
        let count = self.pending.len().saturating_sub(hold);
        let packets: Vec<_> = self.pending.drain(..count).collect();
        for packet in &packets {
            if packet.bytes.len() != 16 || !packet.bytes.starts_with(b"MOCK") || packet.bytes[4..12] != packet.pts.to_be_bytes() {
                self.state = State::Failed;
                return Err(Refusal::InvalidPacket);
            }
        }
        Ok(packets)
    }
}

impl EncodeSession for MockSession {
    fn submit(&mut self, slot: Slot<'_>) -> Result<Credits, Refusal> {
        if self.state != State::Open {
            return Err(Refusal::InvalidState);
        }
        let packet = self.sample(slot).inspect_err(|_| self.state = State::Failed)?;
        self.pending.push_back(packet);
        self.submitted += 1;
        Ok(Credits { token: slot.token })
    }

    fn poll(&mut self) -> Result<Vec<Packet>, Refusal> {
        self.take(self.delay)
    }

    fn flush(&mut self) -> Result<Vec<Packet>, Refusal> {
        let packets = self.take(0)?;
        self.state = State::Drained;
        Ok(packets)
    }

    fn cancel(&mut self) {
        self.pending.clear();
        self.state = State::Cancelled;
    }

    fn close(self) -> Result<(), Refusal> {
        match self.state {
            State::Drained | State::Cancelled => Ok(()),
            State::Open | State::Failed => Err(Refusal::InvalidState),
        }
    }
}
