//! Host side of one v1 connection. Outgoing operations return messages for the
//! caller to write. Feed decoded helper messages to receive and transport errors
//! to fail. This state machine does no I/O and owns no destination.

use std::collections::BTreeSet;
use std::io;

use super::ring::Ring;
use super::{Av1Config, Message, PROTOCOL, Plan, invalid};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureAction {
    /// Only if the in-house encoder also satisfies the original request.
    FallbackToInhouse,
    FailAndPreserve,
}

#[derive(Debug, Default)]
enum Phase {
    #[default]
    AwaitHello,
    Ready(Vec<String>),
    Streaming {
        ring: Ring,
        flushing: bool,
    },
    Drained,
    Closed,
    Failed,
}

#[derive(Debug, Default)]
pub struct Session {
    phase: Phase,
    submitted: bool,
    // One displayed temporal unit per input PTS, independent of slot reuse.
    pending: BTreeSet<i64>,
    last_dts: Option<i64>,
}

impl Session {
    pub fn may_fallback_to_inhouse(&self) -> bool {
        !self.submitted && !matches!(self.phase, Phase::Closed)
    }

    /// Failure before Hello includes an absent helper. Submission commits the
    /// stream even if the first Frame write subsequently fails partway through.
    pub fn fail(&mut self) -> FailureAction {
        if matches!(self.phase, Phase::Closed) {
            return FailureAction::FailAndPreserve;
        }
        self.phase = Phase::Failed;
        self.pending.clear();
        if self.may_fallback_to_inhouse() { FailureAction::FallbackToInhouse } else { FailureAction::FailAndPreserve }
    }

    /// Protocol violations and helper Error are terminal. Keep the packet bytes
    /// with the caller, who can mux them after this check succeeds.
    pub fn receive(&mut self, message: &Message) -> io::Result<()> {
        let result = self.accept(message);
        if result.is_err() {
            self.fail();
        }
        result
    }

    fn accept(&mut self, message: &Message) -> io::Result<()> {
        match (&mut self.phase, message) {
            (Phase::Failed | Phase::Closed, _) => return Err(invalid("encoder session has ended")),
            (_, Message::Error { message }) => return Err(io::Error::other(message.clone())),
            (Phase::AwaitHello, Message::Hello { protocol: PROTOCOL, backends, .. }) => {
                self.phase = Phase::Ready(backends.clone());
            }
            (Phase::Streaming { ring, .. }, Message::Frame { slot, pts }) => ring.release(*slot, *pts)?,
            (Phase::Streaming { .. }, Message::Packet { pts, dts, .. }) => {
                // Decode order is increasing. Presentation order may differ with reordering.
                if self.last_dts.is_some_and(|last| *dts <= last) {
                    return Err(invalid("packet DTS must increase"));
                }
                if !self.pending.remove(pts) {
                    return Err(invalid("unknown or duplicate packet PTS"));
                }
                self.last_dts = Some(*dts);
            }
            (Phase::Streaming { ring, flushing: true }, Message::Flush) => {
                if !ring.is_idle() || !self.pending.is_empty() {
                    return Err(invalid("helper flushed before returning all slots and packets"));
                }
                self.phase = Phase::Drained;
            }
            _ => return Err(invalid("unexpected encoder helper message")),
        }
        Ok(())
    }

    pub fn open(&mut self, plan: &Plan, config: Av1Config, slots: u8) -> io::Result<Message> {
        let Phase::Ready(backends) = &self.phase else { return Err(invalid("expected Hello before Open")) };
        if !backends.iter().any(|name| name == plan.receipt().wire_name) {
            return Err(invalid("backend was not advertised by this helper"));
        }
        let message = plan.open_v1(config)?;
        self.phase = Phase::Streaming { ring: Ring::new(&config, slots)?, flushing: false };
        Ok(message)
    }

    /// Read the layout or look up the writable range of a reservation.
    pub fn ring(&self) -> io::Result<&Ring> {
        match &self.phase {
            Phase::Streaming { ring, .. } => Ok(ring),
            _ => Err(invalid("encoder ring is not open")),
        }
    }

    pub fn acquire(&mut self, pts: i64) -> io::Result<Option<u8>> {
        match &mut self.phase {
            Phase::Streaming { ring, flushing: false } => ring.acquire(pts),
            _ => Err(invalid("cannot acquire a slot outside Open through Flush")),
        }
    }

    pub fn submit(&mut self, slot: u8, pts: i64) -> io::Result<Message> {
        let Phase::Streaming { ring, flushing: false } = &mut self.phase else { return Err(invalid("encoder is not accepting frames")) };
        let frame = ring.submit(slot, pts)?;
        self.submitted = true;
        self.pending.insert(pts);
        Ok(frame)
    }

    pub fn flush(&mut self) -> io::Result<Message> {
        let Phase::Streaming { ring, flushing } = &mut self.phase else { return Err(invalid("encoder is not open")) };
        if *flushing || ring.has_reservations() {
            return Err(invalid("already flushing or still writing an input frame"));
        }
        *flushing = true;
        Ok(Message::Flush)
    }

    pub fn close(&mut self) -> io::Result<Message> {
        if !matches!(self.phase, Phase::Drained) {
            return Err(invalid("expected Flush echo before Close"));
        }
        self.phase = Phase::Closed;
        Ok(Message::Close)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder_helper::{Chroma, Codec, Refusal, Request, negotiate, test_config};

    fn request() -> Request {
        Request { codec: Codec::Av1, chroma: Chroma::Yuv420, bit_depth: test_config().bit_depth, alpha: false }
    }

    fn hello(names: &[String]) -> Message {
        Message::Hello { protocol: PROTOCOL, helper_version: "1".into(), backends: names.to_vec() }
    }

    fn opened() -> Session {
        let names = ["svt-av1".into()];
        let plan = negotiate(request(), &names).unwrap();
        let mut session = Session::default();
        session.receive(&hello(&names)).unwrap();
        session.open(&plan, test_config(), 4).unwrap();
        session
    }

    fn frame(session: &mut Session, pts: i64) -> Message {
        let slot = session.acquire(pts).unwrap().unwrap();
        session.submit(slot, pts).unwrap()
    }

    fn packet(pts: i64, dts: i64) -> Message {
        Message::Packet { pts, dts, keyframe: true, bytes: vec![1] }
    }

    #[test]
    fn absent_helper_or_empty_hello_allows_fallback() {
        assert_eq!(Session::default().fail(), FailureAction::FallbackToInhouse);
        let mut session = Session::default();
        session.receive(&hello(&[])).unwrap();
        assert_eq!(negotiate(request(), &[]), Err(Refusal::NoBackends));
        assert_eq!(session.fail(), FailureAction::FallbackToInhouse);
        assert!(session.receive(&hello(&["svt-av1".into()])).is_err());
    }

    #[test]
    fn open_needs_this_helpers_hello_and_zero_frames_still_need_flush_echo() {
        let mut session = Session::default();
        let plan = negotiate(request(), &["svt-av1".into()]).unwrap();
        assert!(session.open(&plan, test_config(), 4).is_err());
        assert!(session.acquire(0).is_err());
        let names = ["libaom".into()];
        session.receive(&hello(&names)).unwrap();
        assert!(session.open(&plan, test_config(), 4).is_err());
        let plan = negotiate(request(), &names).unwrap();
        session.open(&plan, test_config(), 4).unwrap();
        assert!(session.open(&plan, test_config(), 4).is_err());
        assert!(session.close().is_err());
        session.flush().unwrap();
        assert!(session.close().is_err());
        session.receive(&Message::Flush).unwrap();
        session.close().unwrap();
        assert!(session.close().is_err());
        assert!(!session.may_fallback_to_inhouse());
    }

    #[test]
    fn submission_not_reservation_or_packet_commits_the_stream() {
        let error = Message::Error { message: "encoder stopped".into() };
        let mut before = opened();
        let slot = before.acquire(0).unwrap().unwrap();
        assert!(before.submit(slot, 1).is_err());
        assert!(before.receive(&error).is_err());
        assert!(before.may_fallback_to_inhouse());
        assert!(before.submit(slot, 0).is_err());

        let mut after = opened();
        let echo = frame(&mut after, 0);
        assert!(!after.may_fallback_to_inhouse());
        assert!(after.receive(&error).is_err());
        assert!(after.receive(&echo).is_err());
        assert!(after.flush().is_err());
        assert_eq!(after.fail(), FailureAction::FailAndPreserve);
    }

    #[test]
    fn drain_allows_delayed_packets_and_out_of_order_releases() {
        let mut session = opened();
        let first = session.acquire(0).unwrap().unwrap();
        let second = session.acquire(1).unwrap().unwrap();
        assert!(session.submit(second, 1).is_err());
        assert!(session.flush().is_err());
        let a = session.submit(first, 0).unwrap();
        let b = session.submit(second, 1).unwrap();
        session.receive(&b).unwrap();
        session.flush().unwrap();
        assert!(session.flush().is_err());
        assert!(session.acquire(2).is_err());
        session.receive(&packet(1, -1)).unwrap();
        session.receive(&a).unwrap();
        session.receive(&packet(0, 0)).unwrap();
        session.receive(&Message::Flush).unwrap();
        assert_eq!(session.close().unwrap(), Message::Close);
    }

    #[test]
    fn invalid_helper_order_and_regressing_decode_time_are_terminal() {
        let mut early = opened();
        assert!(early.receive(&packet(0, 0)).is_err());
        assert!(early.acquire(0).is_err());
        let mut session = opened();
        frame(&mut session, 0);
        frame(&mut session, 1);
        session.receive(&packet(0, 0)).unwrap();
        assert!(session.receive(&packet(1, -1)).is_err());
        assert_eq!(session.fail(), FailureAction::FailAndPreserve);
    }

    #[test]
    fn premature_flush_echo_cannot_claim_success() {
        for return_slot in [false, true] {
            let mut session = opened();
            let first = frame(&mut session, 0);
            session.receive(&first).unwrap();
            let echo = frame(&mut session, 1);
            session.flush().unwrap();
            session.receive(&packet(0, -1)).unwrap();
            if return_slot {
                session.receive(&echo).unwrap();
            } else {
                session.receive(&packet(1, 0)).unwrap();
            }
            assert!(session.receive(&Message::Flush).is_err());
            assert!(session.close().is_err());
            assert_eq!(session.fail(), FailureAction::FailAndPreserve);
        }
    }

    #[test]
    fn duplicate_packet_cannot_replace_a_missing_presentation_time() {
        let mut session = opened();
        frame(&mut session, 0);
        frame(&mut session, 1);
        session.receive(&packet(0, -1)).unwrap();
        assert!(session.receive(&packet(0, 0)).is_err());
        assert_eq!(session.fail(), FailureAction::FailAndPreserve);
    }
}
