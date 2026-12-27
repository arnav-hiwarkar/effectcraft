//! Host side of one v2 connection. Outgoing operations return messages for the
//! caller to write. Feed decoded helper messages to receive and transport errors
//! to fail. This state machine does no I/O and owns no destination.

use std::io;

use super::ring::{Ring, slot_bytes};
use super::wire::MAX_SLOTS;
use super::{Av1Config, MAX_PACKET_BYTES, Message, Mp4Request, OpenReceipt, PROTOCOL, Plan, invalid};

fn timestamp(index: i64, config: &Av1Config) -> io::Result<i64> {
    index.checked_mul(i64::from(config.fps_den)).ok_or_else(|| invalid("AV1 timestamp overflow"))
}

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
    Opening {
        backend: &'static str,
        config: Av1Config,
        slots: u8,
    },
    Streaming {
        ring: Ring,
        receipt: OpenReceipt,
        flushing: bool,
    },
    Drained,
    Closed,
    Failed,
}

#[derive(Debug, Default)]
pub struct Session {
    phase: Phase,
    allow_fallback: bool,
    // Cumulative counts. delivered <= submitted <= acquired. Only packets
    // restore picture credit, independently of slot ownership.
    acquired: i64,
    submitted: i64,
    delivered: i64,
    since_key: u32,
}

impl Mp4Request {
    /// Reserve exactly this much file space before starting the child. Apply the
    /// same admission limit to a session even when using another transport.
    pub fn exchange_bytes(self, slots: u8) -> io::Result<usize> {
        // Budget the ring, one private copy per outstanding picture and one
        // maximum packet. Codec internals require separate host admission.
        let budget = 256 * 1024 * 1024 - MAX_PACKET_BYTES;
        let bytes = slot_bytes(&self.config)?;
        if !(4..=MAX_SLOTS).contains(&slots) || bytes > budget / 2 / usize::from(slots) {
            return Err(invalid("unsupported AV1 slot count or picture budget"));
        }
        Ok(bytes * usize::from(slots))
    }
}

impl Session {
    /// Only for callers that explicitly allow a compatible pre-submission fallback.
    pub fn with_inhouse_fallback() -> Self {
        Self { allow_fallback: true, ..Self::default() }
    }

    pub fn may_fallback_to_inhouse(&self) -> bool {
        self.allow_fallback && self.submitted == 0 && !matches!(self.phase, Phase::Closed)
    }

    /// Failure before Hello includes an absent helper. Submission commits the
    /// stream even if the first Frame write subsequently fails partway through.
    pub fn fail(&mut self) -> FailureAction {
        if matches!(self.phase, Phase::Closed) {
            return FailureAction::FailAndPreserve;
        }
        self.phase = Phase::Failed;
        if self.may_fallback_to_inhouse() { FailureAction::FallbackToInhouse } else { FailureAction::FailAndPreserve }
    }

    /// Cancellation never authorizes a retry, even before Opened.
    pub fn cancel(&mut self) {
        self.allow_fallback = false;
        self.fail();
    }

    /// Protocol violations and helper Error are terminal. Keep the packet bytes
    /// with the caller. This checks metadata, never the AV1 bitstream itself.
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
            (Phase::Opening { backend, config, slots }, Message::Opened(receipt)) => {
                receipt.validate()?;
                let mut expected = *config;
                if expected.level_idx.is_none() {
                    expected.level_idx = receipt.config.level_idx;
                }
                if receipt.backend != *backend || receipt.config != expected || receipt.delay >= *slots {
                    return Err(invalid("helper changed backend, configuration or exceeded the picture window"));
                }
                self.phase = Phase::Streaming { ring: Ring::new(config, *slots)?, receipt: receipt.clone(), flushing: false };
            }
            (Phase::Streaming { ring, .. }, Message::Frame { slot, pts }) => ring.release(*slot, *pts)?,
            (Phase::Streaming { receipt, .. }, Message::Packet { pts, dts, keyframe, bytes }) => {
                let expected = timestamp(self.delivered, &receipt.config)?;
                if self.delivered >= self.submitted || *pts != expected || *dts != expected {
                    return Err(invalid("expected one ordered AV1 packet per submitted picture"));
                }
                if !(1..=MAX_PACKET_BYTES).contains(&bytes.len()) {
                    return Err(invalid("invalid packet length"));
                }
                if !*keyframe && (self.delivered == 0 || self.since_key >= receipt.config.keyframe_interval) {
                    return Err(invalid("missing required AV1 keyframe"));
                }
                self.since_key = if *keyframe { 1 } else { self.since_key + 1 };
                self.delivered += 1;
            }
            (Phase::Streaming { ring, flushing: true, .. }, Message::Flush) => {
                if !ring.is_idle() || self.delivered != self.submitted {
                    return Err(invalid("helper flushed before returning all slots and packets"));
                }
                self.phase = Phase::Drained;
            }
            _ => return Err(invalid("unexpected encoder helper message")),
        }
        Ok(())
    }

    /// Open the requested backend even when Hello also lists a higher priority encoder.
    pub fn open_requested(&mut self, request: Mp4Request, slots: u8) -> io::Result<Message> {
        let Phase::Ready(backends) = &self.phase else { return Err(invalid("expected Hello before Open")) };
        let plan = request.plan(backends)?;
        self.open(&plan, request, slots)
    }

    pub fn open(&mut self, plan: &Plan, request: Mp4Request, slots: u8) -> io::Result<Message> {
        let Phase::Ready(backends) = &self.phase else { return Err(invalid("expected Hello before Open")) };
        if !backends.iter().any(|name| name == plan.receipt().wire_name) {
            return Err(invalid("backend was not advertised by this helper"));
        }
        let message = plan.open_mp4(request, slots)?;
        request.exchange_bytes(slots)?;
        self.phase = Phase::Opening { backend: plan.receipt().wire_name, config: request.config, slots };
        Ok(message)
    }

    /// Available for sample entry construction before the first reservation.
    pub fn receipt(&self) -> Option<&OpenReceipt> {
        match &self.phase {
            Phase::Streaming { receipt, .. } => Some(receipt),
            _ => None,
        }
    }

    /// Read the layout or look up the writable range of a reservation.
    pub fn ring(&self) -> io::Result<&Ring> {
        match &self.phase {
            Phase::Streaming { ring, .. } => Ok(ring),
            _ => Err(invalid("encoder ring is not open")),
        }
    }

    /// The helper has all D later pictures needed for the oldest packet.
    /// Only submitted pictures count here. Reservations are invisible to the helper.
    pub fn packet_due(&self) -> bool {
        let Phase::Streaming { receipt, flushing: false, .. } = &self.phase else { return false };
        self.submitted - self.delivered > i64::from(receipt.delay)
    }

    /// Retry the same timestamp after receiving a packet or a slot echo.
    pub fn acquire(&mut self, pts: i64) -> io::Result<Option<u8>> {
        let Phase::Streaming { ring, receipt, flushing: false } = &mut self.phase else { return Err(invalid("encoder is not accepting frames")) };
        if pts != timestamp(self.acquired, &receipt.config)? {
            return Err(invalid("expected continuous AV1 input timestamps from zero"));
        }
        // Delay counts *later* pictures. Reserve one credit for the picture itself.
        if self.acquired - self.delivered > i64::from(receipt.delay) {
            return Ok(None);
        }
        let next = self.acquired.checked_add(1).ok_or_else(|| invalid("AV1 frame count overflow"))?;
        let slot = ring.acquire(pts)?;
        if slot.is_some() {
            self.acquired = next;
        }
        Ok(slot)
    }

    pub fn submit(&mut self, slot: u8, pts: i64) -> io::Result<Message> {
        let Phase::Streaming { ring, flushing: false, .. } = &mut self.phase else { return Err(invalid("encoder is not accepting frames")) };
        let frame = ring.submit(slot, pts)?;
        self.submitted += 1;
        Ok(frame)
    }

    pub fn flush(&mut self) -> io::Result<Message> {
        let Phase::Streaming { ring, flushing, .. } = &mut self.phase else { return Err(invalid("encoder is not open")) };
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
    use crate::encoder_helper::{Backend, Chroma, Codec, Refusal, Request, negotiate, test_config};

    fn request() -> Request {
        Request { codec: Codec::Av1, chroma: Chroma::Yuv420, bit_depth: test_config().bit_depth, alpha: false }
    }

    fn hello(names: &[String]) -> Message {
        Message::Hello { protocol: PROTOCOL, helper_version: "1".into(), backends: names.to_vec() }
    }

    fn mp4() -> Mp4Request {
        Mp4Request { backend: Backend::SvtAv1, config: test_config() }
    }

    fn opening(mut session: Session, config: Av1Config) -> (Session, OpenReceipt) {
        let names = ["svt-av1".into(), "libaom".into()];
        let plan = negotiate(request(), &names).unwrap();
        session.receive(&hello(&names)).unwrap();
        session.open(&plan, Mp4Request { config, ..mp4() }, 4).unwrap();
        let receipt = OpenReceipt {
            backend: names[0].clone(),
            backend_version: "test".into(),
            config: Av1Config { level_idx: Some(9), ..config },
            delay: 1,
            av1c: [0x81, 9, 0x0c, 0],
        };
        (session, receipt)
    }

    fn opened() -> Session {
        let (mut session, receipt) = opening(Session::with_inhouse_fallback(), test_config());
        session.receive(&Message::Opened(receipt)).unwrap();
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
        assert_eq!(Session::default().fail(), FailureAction::FailAndPreserve);
        assert_eq!(Session::with_inhouse_fallback().fail(), FailureAction::FallbackToInhouse);
        let mut cancelled = Session::with_inhouse_fallback();
        cancelled.cancel();
        assert_eq!(cancelled.fail(), FailureAction::FailAndPreserve);
        let mut session = Session::with_inhouse_fallback();
        session.receive(&hello(&[])).unwrap();
        assert_eq!(negotiate(request(), &[]), Err(Refusal::NoBackends));
        assert_eq!(session.fail(), FailureAction::FallbackToInhouse);
        assert!(session.receive(&hello(&["svt-av1".into()])).is_err());
    }

    #[test]
    fn open_needs_this_helpers_hello_and_zero_frames_still_need_flush_echo() {
        let mut session = Session::default();
        let plan = negotiate(request(), &["svt-av1".into()]).unwrap();
        assert!(session.open(&plan, mp4(), 4).is_err());
        assert!(session.acquire(0).is_err());
        let names = ["libaom".into()];
        session.receive(&hello(&names)).unwrap();
        assert!(session.open(&plan, mp4(), 4).is_err());
        let plan = negotiate(request(), &names).unwrap();
        let req = Mp4Request { backend: Backend::LibAom, ..mp4() };
        session.open(&plan, req, 4).unwrap();
        assert!(session.open(&plan, req, 4).is_err());
        assert!(session.receipt().is_none());
        assert!(session.ring().is_err());
        assert!(session.acquire(0).is_err());
        assert!(session.submit(0, 0).is_err());
        assert!(session.flush().is_err());
        let receipt = OpenReceipt {
            backend: names[0].clone(),
            backend_version: "test".into(),
            config: Av1Config { level_idx: Some(9), ..req.config },
            delay: 0,
            av1c: [0x81, 9, 0x0c, 0],
        };
        session.receive(&Message::Opened(receipt.clone())).unwrap();
        assert_eq!(session.receipt(), Some(&receipt));
        assert!(session.close().is_err());
        session.flush().unwrap();
        assert!(session.close().is_err());
        session.receive(&Message::Flush).unwrap();
        session.close().unwrap();
        assert!(session.close().is_err());
        assert!(!session.may_fallback_to_inhouse());
    }

    #[test]
    fn changed_or_unusable_receipt_ends_the_connection_before_input() {
        let config = Av1Config { level_idx: Some(9), ..test_config() };
        let (_, good) = opening(Session::default(), config);
        for bad in [
            OpenReceipt { backend: "libaom".into(), ..good.clone() },
            OpenReceipt { backend_version: String::new(), ..good.clone() },
            OpenReceipt { delay: 4, ..good.clone() },
            OpenReceipt { config: Av1Config { fps_den: 2, ..config }, ..good.clone() },
            OpenReceipt { config: Av1Config { level_idx: Some(8), ..config }, av1c: [0x81, 8, 0x0c, 0], ..good.clone() },
            OpenReceipt { av1c: [0x81, 8, 0x0c, 0], ..good.clone() },
            OpenReceipt { av1c: [0x81, 9, 0x4c, 0], ..good.clone() },
            OpenReceipt { av1c: [0; 4], ..good.clone() },
        ] {
            let (mut session, valid) = opening(Session::default(), config);
            assert!(session.receive(&Message::Opened(bad)).is_err());
            assert!(session.receive(&Message::Opened(valid)).is_err());
            assert!(session.acquire(0).is_err());
            assert_eq!(session.fail(), FailureAction::FailAndPreserve);
        }
    }

    #[test]
    fn slot_returns_cannot_extend_the_packet_window_or_advance_the_clock() {
        let config = Av1Config { fps_num: 30_000, fps_den: 1001, ..test_config() };
        let (mut session, receipt) = opening(Session::default(), config);
        session.receive(&Message::Opened(receipt)).unwrap();
        assert!(session.acquire(1).is_err());
        for pts in [0, 1001] {
            let echo = frame(&mut session, pts);
            session.receive(&echo).unwrap();
        }
        assert!(session.acquire(3003).is_err());
        assert_eq!(session.acquire(2002).unwrap(), None);
        session.receive(&packet(0, 0)).unwrap();
        let echo = frame(&mut session, 2002);
        session.receive(&echo).unwrap();
        session.flush().unwrap();
        session.receive(&packet(1001, 1001)).unwrap();
        session.receive(&packet(2002, 2002)).unwrap();
        session.receive(&Message::Flush).unwrap();
        session.close().unwrap();
    }

    #[test]
    fn reordered_shifted_or_non_key_start_is_terminal() {
        for bad in [
            packet(1, -1),
            packet(1, 0),
            packet(0, 1),
            Message::Packet { pts: 0, dts: 0, keyframe: false, bytes: vec![1] },
            Message::Packet { pts: 0, dts: 0, keyframe: true, bytes: vec![] },
        ] {
            let mut session = opened();
            frame(&mut session, 0);
            frame(&mut session, 1);
            assert!(session.receive(&bad).is_err());
            assert!(session.flush().is_err());
            assert_eq!(session.fail(), FailureAction::FailAndPreserve);
        }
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
        session.receive(&packet(0, 0)).unwrap();
        session.receive(&a).unwrap();
        session.receive(&packet(1, 1)).unwrap();
        session.receive(&Message::Flush).unwrap();
        assert_eq!(session.close().unwrap(), Message::Close);
    }

    #[test]
    fn invalid_helper_order_and_regressing_decode_time_are_terminal() {
        let mut early = opened();
        assert!(early.receive(&packet(0, 0)).is_err());
        assert!(early.acquire(0).is_err());
        for dts in [-1, 2] {
            let mut session = opened();
            frame(&mut session, 0);
            frame(&mut session, 1);
            session.receive(&packet(0, 0)).unwrap();
            assert!(session.receive(&packet(1, dts)).is_err());
            assert_eq!(session.fail(), FailureAction::FailAndPreserve);
        }
    }

    #[test]
    fn premature_flush_echo_cannot_claim_success() {
        for return_slot in [false, true] {
            let mut session = opened();
            let first = frame(&mut session, 0);
            session.receive(&first).unwrap();
            let echo = frame(&mut session, 1);
            session.flush().unwrap();
            session.receive(&packet(0, 0)).unwrap();
            if return_slot {
                session.receive(&echo).unwrap();
            } else {
                session.receive(&packet(1, 1)).unwrap();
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
        session.receive(&packet(0, 0)).unwrap();
        assert!(session.receive(&packet(0, 1)).is_err());
        assert_eq!(session.fail(), FailureAction::FailAndPreserve);
    }
}
