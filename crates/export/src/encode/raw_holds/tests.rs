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
    let ends: Vec<_> = samples
        .iter()
        .scan(0, |t, &(_, n)| {
            *t += n;
            Some(*t)
        })
        .collect();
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

#[test]
fn leading_picture_is_immediate_and_a_failed_deferred_write_stops_the_group() {
    let mut holds = Holds { tick: 1, limit: 60, ..Default::default() };
    let run = PacketRun::Held(Arc::new(packet(7)), 42);
    let mut written = 0;
    holds
        .write(&run, 42, |_| {
            written += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(written, 1);
    let result = holds.flush(|_| {
        written += 1;
        Err(crate::ExportError::Cancelled)
    });
    assert!(matches!(result, Err(crate::ExportError::Cancelled)));
    assert_eq!(written, 2);
    assert_eq!(holds.saved, 0);
}

// Original generated artwork. A single red exposure on clear blue separates
// otherwise identical holds. Compare complete stored rows, including padding.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn odd_raw_movie_expands_to_every_cfr_picture_and_the_same_pcm_clock() {
    use craft_media::isobmff::{TrackKind, open};
    use effectcraft_project::render_queue::{AudioOutput, Channels, OutputModule, RenderSettings, TimeSpan};
    use effectcraft_project::{Comp, ItemKind, LayerSource, Project, Solid, build};
    use effectcraft_render::{NoFootage, passes::block_on};

    use crate::{Fanout, Job, JobOptions, export_with_setup, kept::RateReuse};

    let rate = FrameRate::FPS_29_97;
    let mut project = Project::default();
    project.settings.gpu_acceleration = false;
    let mut comp = Comp::new(33, 21, rate, rate.tick_of(131));
    comp.background = [0.0, 0.0, 1.0];
    let solid = Solid { width: 17, height: 11, color: [1.0, 0.0, 0.0], pixel_aspect: 1.0 };
    let item = project.add_item("Red", Default::default(), None, ItemKind::Solid(solid));
    let mut layer = build::layer(&mut project, &comp, "Pulse", LayerSource::Solid { item }, (17, 11), None);
    (layer.in_point, layer.out_point) = (rate.tick_of(61), rate.tick_of(62));
    comp.layers.push(layer);
    let comp = project.add_item("Holds", Default::default(), None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let dir = tempfile::tempdir().unwrap();
    for channels in [Channels::Rgb, Channels::Rgba] {
        let output = OutputModule { channels, audio: AudioOutput::On, audio_sample_rate: 48_000, ..OutputModule::for_format(OutputFormat::Uncompressed) };
        let export = |enabled: bool| {
            let path = dir.path().join(format!("{channels:?}-{enabled}.mov"));
            let job = Job {
                project: &project,
                comp,
                settings: &settings,
                output: &output,
                path: path.to_str().unwrap(),
                expr: None,
                footage: &NoFootage,
                accel: None,
                nested_switches: true,
                sink: None,
                options: JobOptions { strict_footage: true, ..Default::default() },
            };
            let mut saved = None;
            let mut done = 0;
            let report = block_on(export_with_setup(
                &job,
                &mut |p| {
                    assert!(p.done >= done && p.done <= p.total);
                    done = p.done;
                    true
                },
                RateReuse::Whole,
                false,
                Fanout::default(),
                |cx| cx.raw_mov_vfr = enabled.then(Default::default),
                |cx| saved = cx.raw_mov_vfr.as_ref().and_then(|stats| stats.get().copied()),
            ))
            .unwrap();
            assert_eq!((report.frames, done), (131, 131));
            assert!(report.audio);
            let bytes = std::fs::read(path).unwrap();
            let movie = open(bytes.as_slice()).unwrap();
            let video = movie.tracks.iter().find(|t| t.kind == TrackKind::Video).unwrap();
            let audio = movie.tracks.iter().find(|t| t.kind == TrackKind::Audio).unwrap();
            assert_eq!(i64::from(video.timescale), rate.num);
            assert_eq!(audio.timescale, 48_000);
            assert_eq!(video.tkhd_duration, movie.duration);
            assert_eq!(saved.is_some(), enabled);
            assert_eq!(video.samples.len() as u64 + saved.unwrap_or_default(), report.frames);
            let mut pictures = Vec::new();
            let mut deltas = Vec::new();
            for sample in &video.samples {
                let start = pictures.len() as i64 * rate.den;
                assert_eq!((sample.pts, sample.dts), (start, start));
                let delta = i64::from(sample.duration);
                assert!(sample.is_sync && delta > 0 && delta % rate.den == 0);
                deltas.push(delta);
                let data = &bytes[sample.offset as usize..][..sample.size as usize];
                pictures.extend(std::iter::repeat_n(data.to_vec(), (delta / rate.den) as usize));
            }
            deltas.sort_unstable();
            assert_eq!(deltas[deltas.len() / 2], rate.den);
            assert_eq!(pictures.len() as u64, report.frames);
            assert_ne!(pictures[60], pictures[61]);
            assert_eq!(pictures[60], pictures[62]);
            let mut pcm = Vec::new();
            let mut end = 0;
            for sample in &audio.samples {
                assert_eq!(sample.dts, end);
                end += i64::from(sample.duration);
                pcm.extend_from_slice(&bytes[sample.offset as usize..][..sample.size as usize]);
            }
            assert!(!pcm.is_empty());
            (pictures, pcm, end, audio.tkhd_duration, movie.duration)
        };
        let baseline = export(false);
        let compact = export(true);
        assert!(baseline == compact, "expanded raw MOV or PCM changed for {channels:?}");
    }
}
