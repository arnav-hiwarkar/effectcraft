//! Exercise the group boundary with real AV1 packets without requiring
//! an installed program. This checks replay, not libaom rate control.

use craft_video::av1::{self, EncoderConfig, decode::Decoder};

use super::*;

fn request(frames: u64) -> Request {
    let plain = Software::parse("aom-av1-rt10-loop", "/opt/aomenc").unwrap();
    assert!(plain.is_err());
    let name = format!("aom-av1-rt10-loop@sha256:{}", "ab".repeat(32));
    let route = Software::parse(&name, "/opt/aomenc").unwrap().unwrap();
    let r = HardwareRequest {
        codec: HardwareCodec::Av1,
        width: 64,
        height: 64,
        bit_depth: 8,
        rate: [30000, 1001],
        primaries: 1,
        transfer: 1,
        matrix: 1,
        keyint: 3,
        frames,
        bitrate_kbps: 1000,
        quality: None,
    };
    for bad in [
        HardwareRequest { frames: 5, ..r },
        HardwareRequest { bit_depth: 10, ..r },
        HardwareRequest { width: 65, ..r },
        HardwareRequest { quality: Some(80), ..r },
    ] {
        assert!(route.request(&bad).is_err());
    }
    route.request(&r).unwrap()
}

// Delay one packet so that the seed and the new tail both require drain.
struct Local {
    encoder: av1::Encoder,
    packets: Vec<HardwarePacket>,
    left: u32,
    at: i64,
}

fn encoder(r: Request) -> av1::Encoder {
    let mut cfg = EncoderConfig::new(r.width, r.height, r.fps_num, r.fps_den);
    cfg.keyint = r.keyint;
    cfg.rate = av1::RateControl::ConstantQ(80);
    av1::Encoder::new(cfg).unwrap()
}

fn frame(y: &[u8], u: &[u8], v: &[u8], encoder: &mut av1::Encoder) -> av1::Packet {
    let words = |p: &[u8]| p.iter().copied().map(u16::from).collect::<Vec<_>>();
    encoder.encode(&av1::Frame { y: &words(y), u: &words(u), v: &words(v), y_stride: 64, uv_stride: 32 }).unwrap()
}

impl HardwareJob for Local {
    fn description(&self) -> String {
        "test".into()
    }
    fn on_hardware(&self) -> bool {
        false
    }
    fn codec_config(&self) -> &[u8] {
        &[]
    }
    fn reorder(&self) -> u32 {
        0
    }
    fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
        assert!(self.left > 0);
        let packet = frame(y, u, v, &mut self.encoder);
        self.packets.push(HardwarePacket { data: packet.data, key: packet.keyframe, pts: self.at, dts: self.at });
        self.at += 1001;
        self.left -= 1;
        Ok(())
    }
    fn take_packets(&mut self) -> Result<Vec<HardwarePacket>> {
        Ok(self.packets.drain(..self.packets.len().saturating_sub(1)).collect())
    }
    fn finish(&mut self) -> Result<Vec<HardwarePacket>> {
        assert_eq!(self.left, 0);
        Ok(std::mem::take(&mut self.packets))
    }
    fn reject(&mut self, why: &str) {
        panic!("{why}")
    }
}

fn replay(r: Request, tail: Option<u32>) -> Replay<'static> {
    let make = move |left| -> Encoder<'static> { Box::new(Local { encoder: encoder(r), packets: Vec::new(), left, at: 0 }) };
    let restart = move |frames| {
        assert_eq!(Some(frames), tail);
        Ok(make(frames))
    };
    Replay::new(make(r.keyint), r, None, Box::new(restart))
}

#[test]
fn replay_decodes_from_keys_and_rebuilds_the_matched_prefix_on_a_late_chroma_change() {
    // One full hit before a late mismatch, a partial last group, and a pure loop.
    for (count, change, tail) in [(10, Some(8), Some(4)), (7, None, Some(1)), (9, None, None)] {
        let r = request(count);
        let mut job = replay(r, tail);
        let mut packets = Vec::new();
        let mut inputs = Vec::new();
        for i in 0..count {
            let y = vec![if i % 3 == 2 { 160 } else { 80 }; 64 * 64];
            let u = vec![106; 32 * 32];
            let mut v = vec![132; 32 * 32];
            if Some(i) == change {
                v[31 * 32..].fill(213);
            }
            job.submit(&y, &u, &v).unwrap();
            let batch = job.take_packets().unwrap();
            if i == 3 || i == 4 {
                assert!(batch.is_empty(), "a prefix escaped before proving its group");
            }
            packets.extend(batch);
            inputs.push((y, u, v));
        }
        packets.extend(job.finish().unwrap());
        assert_eq!(packets.len(), inputs.len());
        assert_eq!(job.repeated, r.frames - r.keyint - tail.unwrap_or(0));

        let mut decoder = Decoder::with_threads(1);
        let mut reference = encoder(r);
        for (i, (p, (y, u, v))) in packets.iter().zip(inputs).enumerate() {
            let at = i as i64 * i64::from(r.fps_den);
            assert_eq!((p.pts, p.dts), (at, at));
            if i.is_multiple_of(r.keyint as usize) {
                assert!(p.key);
                decoder = Decoder::with_threads(1);
                // Replayed groups always start with fresh encoder state.
                // The real tail stays continuous across any later keys.
                if i > 0 && i as u32 <= r.frames - tail.unwrap_or(0) {
                    reference = encoder(r);
                }
            }
            let _ = frame(&y, &u, &v, &mut reference);
            let decoded = decoder.decode(&p.data).unwrap();
            let [picture] = decoded.as_slice() else { panic!("expected one displayed picture") };
            assert_eq!(picture.planes, reference.last_reconstruction().unwrap());
        }
    }
}

#[test]
fn exact_holds_fit_one_slot_but_a_single_changed_sample_needs_another() {
    let mut seed = Seed::new(request(6));
    let (y, u, mut v) = ([19; 4096], [92; 1024], [152; 1024]);
    seed.raw_left = y.len() + u.len() + v.len();
    assert!(seed.remember([&y, &u, &v], None));
    assert!(seed.remember([&y, &u, &v], None));
    v[1023] += 1;
    assert!(!seed.remember([&y, &u, &v], None));
    seed.coded_left = 1;
    assert!(!seed.capture(&[HardwarePacket { pts: 0, dts: 0, key: true, data: vec![1, 2] }], 1001));
}

#[test]
fn failed_tail_restart_exposes_no_partial_group() {
    let r = request(6);
    let mut job = replay(r, None);
    job.restart = Some(Box::new(|_| Err(ExportError::Encode("simulated restart failure".into()))));
    let (y, u, v) = ([19; 4096], [92; 1024], [152; 1024]);
    for i in 0..5 {
        job.submit(&y, &u, &v).unwrap();
        let batch = job.take_packets().unwrap();
        if i >= 3 {
            assert!(batch.is_empty());
        }
    }
    assert!(job.submit(&y, &[93; 1024], &v).is_err());
    assert!(job.take_packets().is_err());
    assert!(job.finish().is_err());
}

#[test]
fn a_delayed_prefix_packet_still_spends_the_rebuild_budget() {
    let mut job = replay(request(6), Some(3));
    let (y, u, v) = ([19; 4096], [92; 1024], [152; 1024]);
    for _ in 0..4 {
        job.submit(&y, &u, &v).unwrap();
        let _ = job.take_packets().unwrap();
    }
    // Local delays the one-picture prefix until it sees the mismatch.
    job.prefix_bytes = 0;
    assert!(job.submit(&y, &[93; 1024], &v).is_err());
    assert!(job.take_packets().is_err());
}

fn same(frame: &I420, y: &[u8], u: &[u8], v: &[u8]) -> bool {
    frame.y == y && frame.u == u && frame.v == v
}

#[test]
fn repeated_screen_states_fit_an_exhausted_seed_and_rebuild_after_a_late_change() {
    let mut screens = screen::Screens::default();
    let mut left = 24 << 20;
    let base = [vec![35; 4356], vec![80; 1089], vec![127; 1089]];
    let mut a = base.clone();
    a[0][131] ^= 1;
    a[0][4355] ^= 2;
    a[1][1088] ^= 4;
    a[2][1088] ^= 8;
    let mut b = a.clone();
    b[2][1088] ^= 16;
    for picture in [&base, &a, &b] {
        assert!(screens.remember(picture.each_ref().map(Vec::as_slice), None, &mut left));
    }
    left = 0;
    for picture in [&a, &base, &b, &a] {
        assert!(screens.remember(picture.each_ref().map(Vec::as_slice), None, &mut left));
    }
    // A proper prefix of a known patch is a different picture.
    let mut prefix = a.clone();
    prefix[2] = base[2].clone();
    assert!(!screens.remember(prefix.each_ref().map(Vec::as_slice), None, &mut left));
    assert!(!screens.matches(7, prefix.each_ref().map(Vec::as_slice), None));
    for (index, picture) in [&base, &a, &b, &a, &base, &b, &a].into_iter().enumerate() {
        let [y, u, v] = picture.each_ref().map(Vec::as_slice);
        assert!(screens.matches(index, [y, u, v], None));
        assert_eq!(screens.visit(index, |frame| same(frame, y, u, v)), Some(true));
    }
    let mut changed = a.clone();
    for plane in 0..3 {
        for byte in 0..changed[plane].len() {
            changed[plane][byte] ^= 1;
            assert!(!screens.matches(6, changed.each_ref().map(Vec::as_slice), None), "plane {plane}, byte {byte}");
            changed[plane][byte] ^= 1;
        }
    }
    assert!(screens.matches(3, a.each_ref().map(Vec::as_slice), None));
}

#[test]
fn screen_rebuilds_partial_blocks_in_each_plane_without_a_second_full_picture() {
    let mut seed = Seed::new(Request { provider: Provider::KvazaarHevcScreen, width: 66, height: 66, ..request(6) });
    let (mut y, mut u, mut v) = ([64; 4356], [100; 1089], [140; 1089]);
    let bytes = y.len() + u.len() + v.len();
    seed.raw_left = bytes + bytes / 8;
    assert!(seed.remember([&y, &u, &v], None));
    y[4355] += 1;
    u[1088] += 2;
    v[1088] += 3;
    assert!(seed.remember([&y, &u, &v], None));
    for _ in 0..2 {
        assert_eq!(seed.pictures.visit(1, |p| same(p, &y, &u, &v)), Some(true));
        assert_eq!(seed.pictures.visit(0, |p| same(p, &[64; 4356], &[100; 1089], &[140; 1089])), Some(true));
    }
    y.fill(128);
    assert!(!seed.remember([&y, &u, &v], None));
}

#[test]
fn screen_loop_rebuilds_the_changed_group_from_its_first_picture() {
    use craft_video::hevc;

    let parse = |name| Software::parse(name, "/opt/kvazaar").unwrap();
    let input = HardwareRequest {
        codec: HardwareCodec::Hevc,
        width: 64,
        height: 64,
        bit_depth: 8,
        rate: [30000, 1001],
        primaries: 1,
        transfer: 1,
        matrix: 1,
        keyint: 3,
        frames: 9,
        bitrate_kbps: 1000,
        quality: None,
    };
    for name in ["kvazaar-screen", "kvazaar-screen-loop"] {
        assert!(parse(name).is_err());
        let route = parse(&format!("{name}@sha256:{}", "ab".repeat(32))).unwrap();
        assert!(route.request(&input).is_ok());
        for bad in [
            HardwareRequest { bit_depth: 10, ..input },
            HardwareRequest { height: 65, ..input },
            HardwareRequest { quality: Some(80), ..input },
            HardwareRequest { transfer: 16, ..input },
        ] {
            assert!(route.request(&bad).is_err());
        }
        assert_eq!(route.request(&HardwareRequest { frames: 5, ..input }).is_ok(), name == "kvazaar-screen");
    }
    let route = parse(&format!("kvazaar-screen-loop@sha256:{}", "ab".repeat(32))).unwrap();
    let r = route.request(&input).unwrap();

    // Stand in for the child with an independent HEVC encoder per group.
    // Compare against encoding the exact originals with fresh state.
    struct LocalHevc {
        encoder: hevc::Encoder,
        packets: Vec<HardwarePacket>,
        index: i64,
    }
    impl LocalHevc {
        fn new() -> Self {
            let mut cfg = hevc::EncoderConfig::new(64, 64, 30000, 1001);
            cfg.keyint = 3;
            cfg.rate = hevc::RateControl::ConstantQp(22);
            Self { encoder: hevc::Encoder::new(cfg).unwrap(), packets: Vec::new(), index: 0 }
        }
    }
    impl HardwareJob for LocalHevc {
        fn description(&self) -> String {
            "HEVC test".into()
        }
        fn on_hardware(&self) -> bool {
            false
        }
        fn codec_config(&self) -> &[u8] {
            &[]
        }
        fn reorder(&self) -> u32 {
            0
        }
        fn submit(&mut self, y: &[u8], u: &[u8], v: &[u8]) -> Result<()> {
            let words = |p: &[u8]| p.iter().copied().map(u16::from).collect::<Vec<_>>();
            let frame = hevc::Frame { y: &words(y), u: &words(u), v: &words(v), y_stride: 64, uv_stride: 32 };
            let packet = self.encoder.encode(&frame).unwrap();
            let at = self.index * 1001;
            self.packets.push(HardwarePacket { data: packet.data, key: packet.keyframe, pts: at, dts: at });
            self.index += 1;
            Ok(())
        }
        fn take_packets(&mut self) -> Result<Vec<HardwarePacket>> {
            Ok(std::mem::take(&mut self.packets))
        }
        fn finish(&mut self) -> Result<Vec<HardwarePacket>> {
            assert_eq!(self.index, 3);
            self.take_packets()
        }
        fn reject(&mut self, why: &str) {
            panic!("{why}")
        }
    }
    let restart: Restart<'_> = Box::new(|frames| {
        assert_eq!(frames, 3);
        Ok(Box::new(LocalHevc::new()))
    });
    let mut job = Replay::new(Box::new(LocalHevc::new()), r, None, restart);
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for group in 0..3 {
        let mut reference = LocalHevc::new();
        for i in 0..3 {
            let (mut y, u, mut v) = ([64; 4096], [100; 1024], [140; 1024]);
            y[i * 128..][..64].fill(200);
            if group == 2 && i == 2 {
                v[1023] += 1;
            }
            job.submit(&y, &u, &v).unwrap();
            let batch = job.take_packets().unwrap();
            if group > 0 && i < 2 {
                assert!(batch.is_empty());
            }
            actual.extend(batch);
            reference.submit(&y, &u, &v).unwrap();
        }
        for mut packet in reference.finish().unwrap() {
            packet.pts += group * 3003;
            packet.dts = packet.pts;
            expected.push(packet);
        }
    }
    actual.extend(job.finish().unwrap());
    assert_eq!(actual, expected);
    assert_eq!(job.replayed_groups(), Some(1));

    // One base and one patch must suffice for A B B. A changed last
    // chroma byte in the third group still requires rebuilding A B.
    let mut repeated = Replay::new(Box::new(LocalHevc::new()), r, None, Box::new(|frames| {
        assert_eq!(frames, 3);
        Ok(Box::new(LocalHevc::new()))
    }));
    for group in 0..3 {
        let mut reference = LocalHevc::new();
        let mut packets = Vec::new();
        for i in 0..3 {
            let (mut y, u, mut v) = ([64; 4096], [100; 1024], [140; 1024]);
            if i > 0 {
                y[128..192].fill(200);
            }
            if group == 0 && i == 2 {
                repeated.seed.as_mut().unwrap().raw_left = 0;
            }
            if group == 2 && i == 2 {
                v[1023] += 1;
            }
            repeated.submit(&y, &u, &v).unwrap();
            packets.extend(repeated.take_packets().unwrap());
            if group > 0 && i < 2 {
                assert!(packets.is_empty());
            }
            reference.submit(&y, &u, &v).unwrap();
        }
        if group == 2 {
            packets.extend(repeated.finish().unwrap());
        }
        let mut expected = reference.finish().unwrap();
        for packet in &mut expected {
            packet.pts += group * 3003;
            packet.dts = packet.pts;
        }
        assert_eq!(packets, expected);
    }
    assert_eq!(repeated.replayed_groups(), Some(1));
}

#[test]
fn sparse_seed_proves_every_byte_and_restores_after_a_failed_prefix_submit() {
    // Neither luma nor chroma ends on a block boundary. Exercise both
    // sides of a patch, a long uncovered gap and the last partial block.
    let pixels = 66 * 66;
    let mut original = [vec![42; pixels], vec![100; pixels / 4], vec![181; pixels / 4]];
    let mut input = original.clone();
    for plane in &mut input {
        plane[128] ^= 1;
        plane[255] ^= 2;
        *plane.last_mut().unwrap() ^= 4;
    }
    let mut store = pictures::Pictures::default();
    let mut left = pixels * 3; // room for two uncompressed pictures
    assert!(store.remember(original.each_ref().map(Vec::as_slice), &mut left));
    assert!(store.remember(input.each_ref().map(Vec::as_slice), &mut left));
    assert!(left > 0);
    let spare = left;
    assert!(store.remember(input.each_ref().map(Vec::as_slice), &mut left));
    assert_eq!(left, spare);
    for p in 0..3 {
        for byte in 0..input[p].len() {
            input[p][byte] ^= 128;
            assert!(!store.matches(1, input.each_ref().map(Vec::as_slice)), "plane {p}, byte {byte}");
            input[p][byte] ^= 128;
        }
    }
    assert!(store.with_frame(1, |_| Err(ExportError::Cancelled)).is_err());
    for (i, expected) in [(2, &input), (0, &original), (1, &input)] {
        assert!(store.matches(i, expected.each_ref().map(Vec::as_slice)));
        store
            .with_frame(i, |frame| {
                assert_eq!([&frame.y, &frame.u, &frame.v], expected.each_ref());
                Ok(())
            })
            .unwrap();
    }
    // A dense luma replacement and one new sparse chroma block exceed
    // the remaining budget. A rejected append must leave no stored entry.
    original[0].fill(111);
    original[1][1] ^= 1;
    left = pixels;
    assert!(!store.remember(original.each_ref().map(Vec::as_slice), &mut left));
    assert_eq!(left, pixels);
    assert!(!store.matches(3, original.each_ref().map(Vec::as_slice)));
}

#[test]
fn sparse_motion_replays_under_two_picture_budget_then_rebuilds_the_exact_changed_group() {
    let r = request(9);
    let mut job = replay(r, Some(3));
    let pixels = 64 * 64;
    job.seed.as_mut().unwrap().raw_left = 2 * (pixels + pixels / 2);
    let mut packets = Vec::new();
    let mut expected = Vec::new();
    let mut reference = encoder(r);
    for index in 0..9 {
        let step = index % 3;
        if step == 0 {
            reference = encoder(r);
        }
        let mut y = vec![80; pixels];
        let mut u = vec![110; pixels / 4];
        let mut v = vec![150; pixels / 4];
        for row in 3..7 {
            y[row * 64 + 4 * step..][..4].fill(190);
        }
        u[step * 130] = 60;
        v[step * 130] = 200;
        if index == 8 {
            *v.last_mut().unwrap() ^= 1;
        }
        expected.push(frame(&y, &u, &v, &mut reference).data);
        job.submit(&y, &u, &v).unwrap();
        let ready = job.take_packets().unwrap();
        if matches!(index, 3 | 4 | 6 | 7) {
            assert!(ready.is_empty());
        }
        packets.extend(ready);
    }
    packets.extend(job.finish().unwrap());
    assert_eq!(job.repeated, r.keyint);
    assert_eq!(packets.len(), expected.len());
    for (i, (packet, bytes)) in packets.iter().zip(expected).enumerate() {
        let at = i as i64 * i64::from(r.fps_den);
        assert_eq!((packet.pts, packet.dts), (at, at));
        assert_eq!(packet.data, bytes, "first differing picture {i}");
    }
}

#[test]
fn retained_input_needs_both_the_exact_generation_and_the_right_seed_phase() {
    let r = request(7);
    let mut job = replay(r, Some(1));
    let (a, b, u, v) = ([77; 4096], [160; 4096], [100; 1024], [150; 1024]);
    // The seed is A A B. A pair match with B at ordinal 4 must not
    // authorize replay of A, even though B is itself in the seed.
    for y in [&a, &a, &b] {
        job.submit(y, &u, &v).unwrap();
        let _ = job.take_packets().unwrap();
    }
    assert!(!job.repeat_planar(0).unwrap());
    assert!(job.repeat_planar(1).unwrap());
    assert!(job.take_packets().unwrap().is_empty());
    assert!(!job.repeat_planar(2).unwrap());
    job.submit(&a, &u, &v).unwrap();
    assert!(job.take_packets().unwrap().is_empty());
    job.submit(&b, &u, &v).unwrap();
    assert_eq!(job.take_packets().unwrap().len(), r.keyint as usize);
    // The next phase and previous generation both contain A, but the
    // movie has less than a full group remaining.
    assert!(!job.repeat_planar(4).unwrap());
    job.submit(&a, &u, &v).unwrap();
    assert_eq!(job.take_packets().unwrap().len() + job.finish().unwrap().len(), 1);
}

#[test]
fn retained_holds_release_only_complete_groups_and_renumber_their_packets() {
    let r = request(9);
    let mut job = replay(r, None);
    let (y, u, v) = ([88; 4096], [101; 1024], [131; 1024]);
    for _ in 0..r.keyint {
        job.submit(&y, &u, &v).unwrap();
        let _ = job.take_packets().unwrap();
    }
    for i in r.keyint..r.frames {
        assert!(job.repeat_planar(u64::from(i - 2)).unwrap());
        let packets = job.take_packets().unwrap();
        if (i + 1).is_multiple_of(r.keyint) {
            assert_eq!(packets.len(), r.keyint as usize);
            assert!(packets[0].key);
            assert_eq!(packets.last().unwrap().pts, i64::from(i) * i64::from(r.fps_den));
        } else {
            assert!(packets.is_empty());
        }
    }
    assert!(job.finish().unwrap().is_empty());
    assert_eq!(job.repeated, r.frames - r.keyint);
}
