//! Deterministic protocol exercise only. Payloads have valid length framing
//! and synthetic metadata, and are not decodable pictures.
use crate::{ActualSettings, Backend, Encoder, Packet, Plan, Refusal, map_rate};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fault {
    #[default]
    None,
    CrashOnOpen,
    SessionLimitOnOpen,
    /// Zero-based input index.
    CrashAtFrame(u64),
    GarbagePacket,
    GarbageConfig,
    Hang,
    WrongPts,
}

#[derive(Debug, Default)]
pub struct MockEncoder {
    fault: Fault,
    delay: u32,
    opened: bool,
    submitted: u64,
    pending: VecDeque<Packet>,
    keyint: u32,
}

impl MockEncoder {
    pub fn new(fault: Fault, delay: u32) -> Self {
        Self { fault, delay, ..Self::default() }
    }
}

impl Encoder for MockEncoder {
    fn open(&mut self, plan: &Plan) -> Result<ActualSettings, Refusal> {
        if self.opened {
            return Err(Refusal::InvalidState);
        }
        if plan.keyint == 0 {
            return Err(Refusal::KeyIntervalUnsupported);
        }
        match self.fault {
            Fault::CrashOnOpen => return Err(Refusal::HelperCrashed),
            Fault::SessionLimitOnOpen => return Err(Refusal::SessionLimit),
            _ => {}
        }
        let mut actual = map_rate(Backend::Mock, plan)?;
        if self.fault == Fault::GarbageConfig {
            actual.mode_label = "unexpected mode".into();
        }
        self.keyint = plan.keyint;
        self.submitted = 0;
        self.opened = true;
        Ok(actual)
    }

    fn submit(&mut self, frame: &[u8]) -> Result<Vec<Packet>, Refusal> {
        if !self.opened {
            return Err(Refusal::InvalidState);
        }
        match self.fault {
            Fault::CrashAtFrame(index) if index == self.submitted => return Err(Refusal::HelperCrashed),
            Fault::Hang => return Err(Refusal::Timeout),
            _ => {}
        }
        let index = self.submitted;
        let dts = i64::try_from(index).map_err(|_| Refusal::InvalidPacket)?;
        let pts = if self.fault == Fault::WrongPts { -1 } else { dts };
        let len = u64::try_from(frame.len()).map_err(|_| Refusal::InvalidMessage)?;
        let mut data = Vec::new();
        if self.fault != Fault::GarbagePacket {
            data.extend_from_slice(&16_u32.to_be_bytes());
            data.extend_from_slice(&len.to_be_bytes());
            data.extend_from_slice(&index.to_be_bytes());
        }
        let key = index.is_multiple_of(u64::from(self.keyint));
        self.submitted = index.checked_add(1).ok_or(Refusal::InvalidPacket)?;
        self.pending.push_back(Packet { data, pts, dts, key });
        if self.pending.len() > self.delay as usize { Ok(self.pending.pop_front().into_iter().collect()) } else { Ok(vec![]) }
    }

    fn flush(&mut self) -> Result<Vec<Packet>, Refusal> {
        if !self.opened {
            return Err(Refusal::InvalidState);
        }
        self.opened = false;
        Ok(self.pending.drain(..).collect())
    }

    fn cancel(&mut self) {
        self.opened = false;
        self.pending.clear();
    }
}
