//! Exercise the real render, codec, cache, staging and mux path on the
//! moving artwork and footage from the kept-packet tests.
use std::fs;
use std::io;
use std::sync::Mutex;

use craft_media::isobmff::{boxes::boxes, open};
use effectcraft_export::{FragmentStream, FragmentedMp4, Report, ResumingStream};

use super::{
    AudioOutput, DiskCache, ExportError, FRAMES, Job, JobOptions, KEYINT, MediaPool, OutputModule, Path, RenderSettings, TimeSpan, export, modules, project,
};

#[derive(Default)]
struct Received {
    data: Vec<u8>,
    boundaries: Vec<(u64, usize)>,
}

#[derive(Default)]
struct Probe {
    received: Mutex<Received>,
    refuse_at_group: bool,
    refuse_finish: bool,
}

impl FragmentStream for Probe {
    fn bytes(&self, data: &[u8]) -> io::Result<()> {
        self.received.lock().unwrap().data.extend_from_slice(data);
        Ok(())
    }

    fn checkpoint(&self, samples: u64) -> io::Result<()> {
        if self.refuse_at_group && samples >= u64::from(KEYINT) {
            return Err(io::Error::other("receiver lost its connection"));
        }
        let mut got = self.received.lock().unwrap();
        let len = got.data.len();
        got.boundaries.push((samples, len));
        Ok(())
    }

    fn finish(&self) -> io::Result<()> {
        if self.refuse_finish {
            return Err(io::Error::other("receiver declined completion"));
        }
        Ok(())
    }
}

fn render(
    dir: &Path,
    project: (&super::Project, super::ItemId),
    om: &OutputModule,
    cache: Option<&DiskCache>,
    mode: Option<FragmentedMp4<'_>>,
) -> effectcraft_export::Result<Report> {
    let path = dir.join("video.mp4");
    let job = Job {
        project: project.0,
        comp: project.1,
        footage: &MediaPool::new(),
        expr: None,
        accel: None,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        output: om,
        path: path.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, kept: cache, fragmented_mp4: mode, ..Default::default() },
    };
    export(&job, &mut |_| true)
}

fn assert_same_samples(progressive: &[u8], fragmented: &[u8]) {
    let a = open(progressive).unwrap();
    let b = open(fragmented).unwrap();
    assert!(!a.fragmented && b.fragmented);
    let (a, b) = (&a.tracks[0], &b.tracks[0]);
    assert_eq!(a.timescale, b.timescale);
    assert_eq!(a.samples.len(), b.samples.len());
    for (i, (x, y)) in a.samples.iter().zip(&b.samples).enumerate() {
        assert_eq!((x.dts, x.pts, x.duration, x.is_sync), (y.dts, y.pts, y.duration, y.is_sync));
        assert_eq!(a.presentation_pts(i), b.presentation_pts(i));
        assert!(progressive[x.offset as usize..][..x.size as usize] == fragmented[y.offset as usize..][..y.size as usize]);
    }
}

fn first_picture(path: &Path, bytes: &[u8]) -> Option<Vec<u8>> {
    fs::write(path, bytes).unwrap();
    let decoded = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-threads", "1", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-pix_fmt", "rgba", "-threads", "1", "-f", "rawvideo", "-"])
        .output();
    let output = match decoded {
        Ok(out) => out,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            crate::ffmpeg_skip("ffmpeg missing for first fragment decode");
            return None;
        }
        Err(err) => panic!("cannot launch decoder: {err}"),
    };
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    Some(output.stdout)
}

#[test]
fn fast_start_prefix_and_final_samples_match_progressive_video() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (p, id) = project(dir);
    let path = dir.join("video.mp4");
    for (name, mut om) in modules().into_iter().filter(|(name, _)| matches!(*name, "hevc" | "av1" | "h264")) {
        om.audio = AudioOutput::Off;
        if name == "hevc" {
            om.codec.profile = effectcraft_export::render_queue::CodecProfile::Main10;
        } else if name == "h264" {
            om.resize.enabled = true;
            om.resize.lock_aspect = false;
            om.resize.width = 63;
            om.resize.height = 47;
        }
        render(dir, (&p, id), &om, None, None).unwrap();
        let progressive = fs::read(&path).unwrap();
        let receiver = Probe::default();
        let mode = FragmentedMp4 { stream: Some(&receiver) };
        let report = render(dir, (&p, id), &om, None, Some(mode)).unwrap();
        let got = receiver.received.into_inner().unwrap();
        assert_eq!(got.data.len() as u64, report.bytes);
        assert!(got.data == fs::read(&path).unwrap());
        assert_eq!(got.boundaries.last(), Some(&(FRAMES, got.data.len())));
        let mut offset = 0;
        for &(samples, end) in &got.boundaries {
            let kinds = boxes(&got.data[offset..end]).map(|b| b.unwrap().kind.0).collect::<Vec<_>>();
            if samples == 0 {
                assert_eq!(kinds, [*b"ftyp", *b"moov"]);
            } else {
                assert_eq!(kinds, [*b"moof", *b"mdat"]);
                let prefix = open(&got.data[..end]).unwrap();
                assert_eq!(prefix.tracks[0].samples.len() as u64, samples);
                assert!(prefix.tracks[0].samples[0].is_sync);
            }
            offset = end;
        }
        assert_eq!(got.boundaries[1].0, 1);
        assert_same_samples(&progressive, &got.data);
        let probe = dir.join("probe.mp4");
        if let Some(expected) = first_picture(&probe, &progressive) {
            let first = first_picture(&probe, &got.data[..got.boundaries[1].1]).unwrap();
            assert_eq!(first.len(), report.width as usize * report.height as usize * 4);
            assert!(first == expected, "{name} first picture differs from progressive output");
        }
    }
}

#[test]
fn disconnect_reuses_whole_groups_and_delivers_only_a_verified_suffix() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (p, id) = project(dir);
    let (_, mut om) = modules().into_iter().find(|(name, _)| *name == "hevc").unwrap();
    om.audio = AudioOutput::Off;
    let path = dir.join("video.mp4");
    fs::write(&path, b"prior").unwrap();
    let cache = DiskCache::open(dir.join("cache"), 1 << 28).unwrap();
    let first = Probe { refuse_at_group: true, ..Default::default() };
    let mode = FragmentedMp4 { stream: Some(&first) };
    let error = render(dir, (&p, id), &om, Some(&cache), Some(mode)).unwrap_err();
    assert!(error.to_string().contains("lost its connection"));
    assert_eq!(fs::read(&path).unwrap(), b"prior");
    cache.flush();

    let mut prior = first.received.into_inner().unwrap();
    let (samples, length) = *prior.boundaries.last().unwrap();
    assert!(length < prior.data.len());
    prior.data.truncate(length);
    let rejected = Probe::default();
    {
        let mut corrupt = prior.data.clone();
        corrupt[length - 1] ^= 1;
        let retry = ResumingStream::new(corrupt.as_slice(), length as u64, samples, &rejected);
        let mode = FragmentedMp4 { stream: Some(&retry) };
        let err = render(dir, (&p, id), &om, Some(&cache), Some(mode)).unwrap_err();
        assert!(err.to_string().contains("stream changed"));
    }
    assert!(rejected.received.into_inner().unwrap().data.is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"prior");

    let next = Probe::default();
    {
        let retry = ResumingStream::new(prior.data.as_slice(), length as u64, samples, &next);
        let mode = FragmentedMp4 { stream: Some(&retry) };
        let report = render(dir, (&p, id), &om, Some(&cache), Some(mode)).unwrap();
        assert!(report.timing.reused_frames >= u64::from(KEYINT));
    }
    let suffix = next.received.into_inner().unwrap();
    assert!(suffix.boundaries[0].0 > samples);
    prior.data.extend_from_slice(&suffix.data);
    assert!(prior.data == fs::read(&path).unwrap());
    render(dir, (&p, id), &om, None, Some(Default::default())).unwrap();
    assert!(prior.data == fs::read(path).unwrap());
}

#[test]
fn late_refusal_keeps_the_name_private_and_retry_needs_no_more_payload() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (p, id) = project(dir);
    let (_, mut om) = modules().into_iter().find(|(name, _)| *name == "av1").unwrap();
    om.audio = AudioOutput::Off;
    let first = Probe { refuse_finish: true, ..Default::default() };
    let mode = FragmentedMp4 { stream: Some(&first) };
    let error = render(dir, (&p, id), &om, None, Some(mode)).unwrap_err();
    assert!(error.to_string().contains("declined completion"));
    let path = dir.join("video.mp4");
    assert!(!path.exists());

    let prior = first.received.into_inner().unwrap();
    let (samples, length) = *prior.boundaries.last().unwrap();
    assert_eq!((samples, length), (FRAMES, prior.data.len()));
    let next = Probe::default();
    let retry = ResumingStream::new(prior.data.as_slice(), length as u64, samples, &next);
    let mode = FragmentedMp4 { stream: Some(&retry) };
    render(dir, (&p, id), &om, None, Some(mode)).unwrap();
    let received = next.received.into_inner().unwrap();
    assert!(received.data.is_empty() && received.boundaries.is_empty());
    assert!(prior.data == fs::read(path).unwrap());
}

#[test]
fn a_requested_audio_edit_cannot_be_silently_lost() {
    let dir = tempfile::tempdir().unwrap();
    let (p, id) = project(dir.path());
    let (_, mut om) = modules().into_iter().find(|(name, _)| *name == "h264").unwrap();
    om.audio = AudioOutput::On;
    let receiver = Probe::default();
    let mode = FragmentedMp4 { stream: Some(&receiver) };
    assert!(matches!(render(dir.path(), (&p, id), &om, None, Some(mode)), Err(ExportError::Unsupported(_))));
    assert!(receiver.received.into_inner().unwrap().data.is_empty());
    assert!(!dir.path().join("video.mp4").exists());
}

#[test]
fn wrong_or_torn_resume_prefixes_never_emit_a_suffix() {
    fn replay(prior: &[u8], length: u64, samples: u64, sink: &Probe) -> io::Result<()> {
        let retry = ResumingStream::new(prior, length, samples, sink);
        retry.bytes(b"ini")?;
        retry.bytes(b"t")?;
        retry.checkpoint(0)?;
        retry.bytes(b"picture")?;
        retry.checkpoint(1)?;
        retry.finish()
    }

    for (prior, length, samples) in [
        (b"initpicturX".as_slice(), 11, 1), // changed picture
        (b"initpic", 11, 1),                // truncated reader
        (b"initpicture", 10, 1),            // mid-fragment offset
        (b"initpicture", 11, 0),            // stale sample count
        (b"initpicture", 11, 2),            // stale byte count
        (b"initpictureX", 12, 2),           // replay ended early
    ] {
        let sink = Probe::default();
        assert!(replay(prior, length, samples, &sink).is_err());
        let received = sink.received.into_inner().unwrap();
        assert!(received.data.is_empty() && received.boundaries.is_empty());
    }
}
