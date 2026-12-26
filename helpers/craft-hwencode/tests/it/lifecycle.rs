use super::{device, protocol};
use craft_hwencode::v2::*;

fn small_request() -> ProbeRequest {
    let mut request = protocol::request();
    (request.plan.width, request.plan.height) = (64, 64);
    request.plan.keyint = 2;
    request
}

#[test]
fn throwaway_frame_is_deterministic_and_the_echo_cannot_downgrade_depth() {
    let request = small_request();
    let encoder = MockEncoder::new(device()).unwrap();
    let reply = encoder.probe(&request).unwrap();
    let json = serde_json::to_vec(&reply).unwrap();
    let mut parsed: ProbeResponse = serde_json::from_slice(&json).unwrap();
    assert_eq!(encoder.probe(&request).unwrap(), parsed);
    let accepted = reply.checked(&request).unwrap();
    let (opened, mut session) = encoder.open(&request.plan).unwrap();
    assert_eq!(opened, accepted);
    session.cancel();
    session.close().unwrap();
    let ProbeResult::Accepted { opened, .. } = &mut parsed.result else { panic!("expected a verified mock sample") };
    opened.actual.plan.depth = 8;
    assert_eq!(parsed.checked(&request), Err(Refusal::SettingsMismatch));
}

#[test]
fn probe_failures_are_decisions_before_any_export_frames() {
    let request = small_request();
    for (fault, reason) in
        [(Fault::ProbeCrash, Refusal::ProbeCrashed), (Fault::ProbeFrameFailed, Refusal::ProbeFrameFailed), (Fault::SessionLimit, Refusal::SessionLimit)]
    {
        let mut encoder = MockEncoder::new(device()).unwrap();
        encoder.fault = Some(fault);
        let probe = || encoder.probe(&request)?.checked(&request);
        assert_eq!(Policy::Auto.start(probe), Ok(Selection::Software(reason)));
        assert_eq!(Policy::Required.start(probe), Err(reason));
    }
}

#[test]
fn delayed_packets_survive_slot_reuse_and_drain_once_in_frame_order() {
    let p = small_request().plan;
    let (layout, size) = Layout::packed(&p).unwrap();
    let mut bytes = vec![0; size];
    let mut encoder = MockEncoder::new(device()).unwrap();
    encoder.delay = 1;
    let (_, mut session) = encoder.open(&p).unwrap();
    let mut output = Vec::new();
    for frame in 0..3 {
        bytes.fill(frame as u8);
        let slot = Slot { token: 17, frame, layout, bytes: &bytes };
        let credit = session.submit(slot).unwrap();
        assert_eq!(credit.token, slot.token);
        bytes.fill(255);
        output.extend(session.poll().unwrap());
        assert_eq!(output.len(), frame as usize);
    }
    output.extend(session.flush().unwrap());
    assert_eq!(output.len(), 3);
    for (index, packet) in output.iter().enumerate() {
        assert_eq!(packet.pts, index as i64 * i64::from(p.rate[1]));
        assert_eq!(packet.dts, packet.pts);
        assert_eq!(packet.key, index.is_multiple_of(p.keyint as usize));
        assert!(packet.bytes.ends_with(&[index as u8; 4]));
    }
    assert_eq!(session.flush(), Err(Refusal::InvalidState));
    assert_eq!(session.submit(Slot { token: 17, frame: 3, layout, bytes: &bytes }), Err(Refusal::InvalidState));
    session.close().unwrap();
}

#[test]
fn cancellation_discards_pending_output_and_rejects_further_work() {
    let p = small_request().plan;
    let (layout, size) = Layout::packed(&p).unwrap();
    let encoder = MockEncoder::new(device()).unwrap();
    let (_, mut session) = encoder.open(&p).unwrap();
    let bytes = vec![0; size];
    let slot = Slot { token: 7, frame: 0, layout, bytes: &bytes };
    session.submit(slot).unwrap();
    session.cancel();
    assert_eq!(session.poll(), Err(Refusal::InvalidState));
    assert_eq!(session.submit(slot), Err(Refusal::InvalidState));
    session.close().unwrap();
}

// Stand in for the host's strict replacement. Only a complete, closed
// session can replace the caller's destination.
fn export(encoder: &MockEncoder, destination: &mut Vec<u8>) -> Result<(), Refusal> {
    let request = small_request();
    let (layout, size) = Layout::packed(&request.plan)?;
    let bytes = vec![0; size];
    let choice = Policy::Auto.start(|| {
        let verified = encoder.probe(&request)?.checked(&request)?;
        let (opened, session) = encoder.open(&request.plan)?;
        if verified != opened {
            return Err(Refusal::SettingsMismatch);
        }
        Ok(session)
    })?;
    let mut session = match choice {
        Selection::Encoder(session) => session,
        Selection::Software(reason) => {
            *destination = format!("software after {reason}").into_bytes();
            return Ok(());
        }
    };
    let mut staged = Vec::new();
    for frame in 0..3 {
        session.submit(Slot { token: 0, frame, layout, bytes: &bytes })?;
        staged.extend(session.poll()?);
    }
    staged.extend(session.flush()?);
    session.close()?;
    *destination = staged.into_iter().flat_map(|packet| packet.bytes).collect();
    Ok(())
}

#[test]
fn post_submit_faults_never_publish_partial_or_fallback_output() {
    let mut encoder = MockEncoder::new(device()).unwrap();
    let mut destination = Vec::new();
    export(&encoder, &mut destination).unwrap();
    assert!(destination.starts_with(b"MOCK"));
    let prior = destination.clone();
    for (fault, reason) in [
        (Fault::Crash(0), Refusal::HelperCrashed),
        (Fault::Crash(1), Refusal::HelperCrashed),
        (Fault::Hang(1), Refusal::Timeout),
        (Fault::BadOffset(1), Refusal::InvalidSlot),
        (Fault::GarbagePacket(2), Refusal::InvalidPacket),
    ] {
        encoder.delay = 1;
        encoder.fault = Some(fault);
        assert_eq!(export(&encoder, &mut destination), Err(reason));
        assert_eq!(destination, prior);
    }
    encoder.fault = Some(Fault::SessionLimit);
    export(&encoder, &mut destination).unwrap();
    assert!(destination.starts_with(b"software"));
}

#[test]
fn both_packed_formats_accept_padding_and_reject_hostile_plane_ranges() {
    for depth in [8, 10] {
        let p = Plan { depth, ..small_request().plan };
        let (mut layout, _) = Layout::packed(&p).unwrap();
        layout.y.stride += 16;
        layout.uv.offset = layout.y.stride * u64::from(p.height);
        let bytes = vec![0; (layout.uv.offset + layout.uv.stride * u64::from(p.height / 2)) as usize];
        let mut slot = Slot { frame: 0, token: 0, layout, bytes: &bytes };
        let (y, uv) = slot.planes(&p).unwrap();
        assert_eq!(y.len() + uv.len(), bytes.len());
        for offset in [0, layout.uv.offset - 2, layout.uv.offset + 2, u64::MAX - 1] {
            slot.layout.uv.offset = offset;
            assert_eq!(slot.planes(&p), Err(Refusal::InvalidSlot));
        }
        slot.layout = layout;
        slot.layout.y.stride = u64::MAX - 1;
        assert_eq!(slot.planes(&p), Err(Refusal::InvalidSlot));
    }
}
