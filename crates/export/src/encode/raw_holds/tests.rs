use super::*;

fn packet(value: u8) -> Packet {
    Packet { data: vec![value], key: true, cto: 0 }
}

#[test]
fn splits_at_packet_changes_window_caps_and_unshared_pulses() {
    let mut holds = Holds { tick: 1001, limit: 60, ..Default::default() };
    let blue = Arc::new(packet(1));
    let twin = Arc::new(packet(1));
    let mut samples = Vec::new();
    let mut write = |video: Video<'_>| {
        match video {
            Video::Ready(sample) => {
                assert!(sample.is_sync && sample.composition_offset == 0);
                assert_eq!(sample.duration % 1001, 0);
                samples.push((sample.data[0], sample.duration / 1001));
            }
            Video::Encoded(ps, _) => samples.extend(ps.iter().map(|p| (p.data[0], 1))),
        }
        Ok(())
    };
    for i in 1..=64 {
        holds.write(&PacketRun::Held(blue.clone(), 1), i, &mut write).unwrap();
    }
    holds.write(&PacketRun::Held(twin, 5), 69, &mut write).unwrap();
    holds.write(&PacketRun::Once(vec![packet(2)]), 70, &mut write).unwrap();
    holds.write(&PacketRun::Held(blue, 2), 72, &mut write).unwrap();
    holds.flush(&mut write).unwrap();
    let expanded: Vec<_> = samples.iter().flat_map(|&(v, n)| std::iter::repeat_n(v, n as usize)).collect();
    let mut expected = vec![1; 72];
    expected[69] = 2;
    assert_eq!(expanded, expected);
    assert_eq!(holds.saved, (expected.len() - samples.len()) as u64);
    // The boundary at 64 is an allocation change even with identical bytes.
    let ends: Vec<_> = samples.iter().scan(0, |t, &(_, n)| { *t += n; Some(*t) }).collect();
    assert!(ends.contains(&60) && ends.contains(&64) && ends.contains(&69));
    assert!(samples.len() < expected.len());
}

#[test]
fn refused_reservation_and_dependent_packets_stay_on_the_original_path() {
    for (budget, cto) in [(Some(0), 0), (None, 1)] {
        let mut holds = Holds { tick: 1, limit: 60, budget, ..Default::default() };
        let run = PacketRun::Held(Arc::new(Packet { cto, ..packet(4) }), 13);
        let mut written = 0;
        holds
            .write(&run, 13, |video| {
                let Video::Encoded(ps, taken) = video else { panic!("changed sample duration") };
                assert_eq!((ps[0].cto, taken), (cto, 13));
                written += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(written, 13);
        assert!(holds.pending.is_none());
    }
}
