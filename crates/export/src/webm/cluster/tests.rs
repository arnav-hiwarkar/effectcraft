use super::*;
use crate::webm::{Frame, el, el_uint, vint};

/// Independent, staged serialization from c2d61cba8. Use the original header
/// helpers and derive sizes from actual vectors, never the streaming layout.
/// Widen subtraction so the oracle also covers extreme synthetic timestamps.
fn staged(frames: &[Frame]) -> Vec<u8> {
    let mut ordered: Vec<_> = frames.iter().collect();
    ordered.sort_by_key(|f| (f.ms, f.track));
    let base = ordered.first().map_or(0, |f| f.ms);
    let mut body = vec![];
    el_uint(&mut body, 0xE7, base.max(0) as u64);
    for f in ordered {
        let rel = (i128::from(f.ms) - i128::from(base)).clamp(-32768, 32767) as i16;
        let mut block = vint(f.track);
        block.extend_from_slice(&rel.to_be_bytes());
        block.push(if f.alpha.is_none() && f.discard_ns == 0 && f.key { 0x80 } else { 0 });
        block.extend_from_slice(&f.data);
        if f.discard_ns != 0 {
            let mut group = vec![];
            el(&mut group, 0xA1, &block);
            el(&mut group, 0x75A2, &f.discard_ns.to_be_bytes());
            el(&mut body, 0xA0, &group);
        } else if let Some(alpha) = &f.alpha {
            let mut group = vec![];
            el(&mut group, 0xA1, &block);
            if let (false, Some(prev)) = (f.key, f.prev_ms) {
                let delta = (i128::from(prev) - i128::from(f.ms)).clamp(i128::from(i64::MIN), -1) as i64;
                let bytes = delta.to_be_bytes();
                el(&mut group, 0xFB, if delta < -32768 { &bytes } else { &bytes[6..] });
            }
            let mut more = vec![];
            el_uint(&mut more, 0xEE, 1);
            el(&mut more, 0xA5, alpha);
            let mut adds = vec![];
            el(&mut adds, 0xA6, &more);
            el(&mut group, 0x75A1, &adds);
            el(&mut body, 0xA0, &group);
        } else {
            el(&mut body, 0xA3, &block);
        }
    }
    let mut cluster = vec![];
    el(&mut cluster, CLUSTER, &body);
    cluster
}

fn video(ms: i64, data: Vec<u8>, alpha: Option<Vec<u8>>, prev_ms: Option<i64>) -> Frame {
    Frame { ms, track: 1, key: prev_ms.is_none(), prev_ms, data, alpha, discard_ns: 0 }
}

fn audio(ms: i64) -> Frame {
    Frame { ms, track: 2, key: true, prev_ms: None, data: vec![0xAB], alpha: None, discard_ns: 0 }
}

fn compare(mut frames: Vec<Frame>) {
    let expected = staged(&frames);
    let mut actual = vec![];
    let mut len = 0;
    write_cluster(&mut actual, &mut len, &mut frames, Frame::packet).unwrap();
    assert_eq!(len, expected.len() as u64);
    assert_eq!(actual, expected);
}

#[test]
fn nested_sizes_match_staging_across_vint_boundaries() {
    // Cross the outer Cluster, BlockGroup and each child at different offsets.
    for n in (95..=128).chain(16_345..=16_384) {
        compare(vec![video(0, vec![1; n], None, None)]);
        compare(vec![Frame { discard_ns: 15_000_000, data: vec![4; n], ..audio(0) }]);
        compare(vec![video(0, vec![1; n], Some(vec![]), None)]);
        compare(vec![video(0, vec![2], Some(vec![3; n]), Some(0))]);
    }
    for width in 1..=8 {
        let reserved = (1u64 << (7 * width)) - 1;
        for n in [reserved - 1, reserved, reserved + 1] {
            if n <= MAX_SIZE {
                assert_eq!(significant(&marked(n).unwrap().to_be_bytes()), vint(n));
            } else {
                assert!(marked(n).is_err());
            }
        }
    }
}

#[test]
fn stable_ties_carried_audio_and_cross_cluster_references_match_staging() {
    compare(vec![]);
    compare(vec![audio(300), audio(280)]);
    compare(vec![audio(20), video(20, vec![9], None, Some(0)), video(20, vec![4], None, None), audio(0)]);
    let mut key = video(400, vec![1], Some(vec![2]), Some(300));
    key.key = true;
    compare(vec![key, video(300, vec![], Some(vec![]), Some(200)), audio(280), video(400, vec![3], Some(vec![4]), Some(400))]);
    compare(vec![video(i64::MAX, vec![1], Some(vec![2]), Some(i64::MIN)), audio(i64::MIN), audio(i64::MIN + 20)]);
}

#[test]
fn sparse_video_splits_before_opus_timestamps_would_collapse() {
    let mut frames = [
        video(0, vec![1], None, None),
        video(40_000, vec![2], Some(vec![3]), Some(0)),
        audio(32_760),
        audio(32_780),
        Frame { discard_ns: 5_000_000, ..audio(40_020) },
    ];
    let mut expected = staged(&[video(0, vec![1], None, None), audio(32_760)]);
    expected.extend(staged(&[audio(32_780), video(40_000, vec![2], Some(vec![3]), Some(0)), Frame { discard_ns: 5_000_000, ..audio(40_020) }]));
    let mut bytes = vec![];
    let mut len = 0;
    write_clusters(&mut bytes, &mut len, &mut frames, Frame::packet).unwrap();
    assert_eq!(bytes, expected);
    assert_eq!(len, bytes.len() as u64);
}

#[test]
fn segment_overflow_is_rejected_before_any_output() {
    let mut frames = [audio(0)];
    let before = MAX_SIZE - staged(&frames).len() as u64;
    let mut output = vec![];
    for initial in [before + 1, u64::MAX] {
        let mut len = initial;
        assert!(matches!(write_cluster(&mut output, &mut len, &mut frames, Frame::packet), Err(ExportError::Encode(_))));
        assert_eq!(len, initial);
        assert!(output.is_empty());
    }
    let mut len = before;
    write_cluster(&mut output, &mut len, &mut frames, Frame::packet).unwrap();
    assert_eq!(len, MAX_SIZE);
    assert!(segment_size(len + 1).is_err());
    assert!(Element::new(CLUSTER, u64::MAX).is_err());
}

/// Interrupt once, then accept at most three bytes per call until the chosen
/// failure offset. Any retry after a hard failure is a bug.
struct Short {
    bytes: Vec<u8>,
    stop: usize,
    zero: bool,
    interrupted: bool,
    failed: bool,
}

impl Write for Short {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        assert!(!self.failed);
        if !self.interrupted {
            self.interrupted = true;
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.bytes.len() == self.stop {
            self.failed = true;
            return if self.zero { Ok(0) } else { Err(io::Error::other("destination refused")) };
        }
        let n = bytes.len().min(3).min(self.stop - self.bytes.len());
        self.bytes.extend_from_slice(&bytes[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn partial_writes_do_not_commit_a_partial_cluster() {
    let mut frames = [video(30, vec![1; 11], Some(vec![2; 13]), Some(0)), audio(40), Frame { discard_ns: 19_000_000, ..audio(60) }];
    let expected = staged(&frames);
    for stop in 0..=expected.len() {
        for zero in [true, false] {
            let mut out = Short { bytes: vec![], stop, zero, interrupted: false, failed: false };
            let mut len = 123;
            let result = write_cluster(&mut out, &mut len, &mut frames, Frame::packet);
            assert_eq!(out.bytes, expected[..stop]);
            if stop == expected.len() {
                result.unwrap();
                assert_eq!(len, 123 + expected.len() as u64);
            } else {
                let Err(ExportError::Io(reason)) = result else { panic!("expected a write failure at {stop}") };
                if !zero {
                    assert_eq!(reason, "destination refused");
                }
                assert_eq!(len, 123);
            }
        }
    }
}
