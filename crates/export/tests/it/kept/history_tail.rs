//! Timing reproductions from fork run 51949790830. Use our small generated
//! moving bar, square and footage instead of attributing old decoded results
//! to this build. Compare against a fresh movie from this very binary.

use super::*;
use effectcraft_render::disk_cache::Kind;
use effectcraft_render::reads::ReadFiles;

#[test]
fn a_short_avc_history_cannot_be_completed_by_an_unchanged_legacy_suffix() {
    // Both edits cross the first IDR. The last third is visually unchanged.
    for (scenes, interval, start, end, audio) in [
        ("cards4k moving4k fractal mattes three", 10, 8, 15, AudioOutput::Off),
        ("grid", 20, 18, 30, AudioOutput::Off),
        ("footage", 20, 18, 30, AudioOutput::On),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut original, id) = project(dir.path());
        let rate = FrameRate::FPS_30;
        let frames = 3 * u64::from(interval);
        let comp = original.comp_mut(id).unwrap();
        comp.frame_rate = rate;
        comp.duration = rate.tick_of(frames as i64);
        let square = &mut comp.layers[0];
        (square.in_point, square.out_point) = (rate.tick_of(start), rate.tick_of(end));
        let changed = edited(&original, id);
        let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
        let mut output = OutputModule::for_format(OutputFormat::H264);
        output.codec.rate_control = RateControlMode::Bitrate;
        output.keyframe_interval = interval;
        output.audio = audio;
        let path = dir.path().join("history.mp4");
        let cache = DiskCache::open(dir.path().join("cache"), 1 << 28).unwrap();
        let render = |project: &Project, cached: bool, legacy: bool| {
            let job = Job {
                project,
                comp: id,
                settings: &settings,
                output: &output,
                path: path.to_str().unwrap(),
                footage: &MediaPool::new(),
                expr: None,
                accel: None,
                sink: None,
                nested_switches: true,
                options: JobOptions { strict_footage: true, kept: cached.then_some(&*cache), ..Default::default() },
            };
            let report = if legacy { export_spliced(&job, &mut |_| true) } else { export(&job, &mut |_| true) }.unwrap();
            cache.flush();
            assert_eq!(report.frames, frames, "{scenes}");
            (std::fs::read(&path).unwrap(), report.timing.reused_frames)
        };

        let fresh = render(&changed, false, false).0;
        let old = render(&original, true, true).0;
        assert!(old != fresh, "{scenes}: invisible edit");
        // Only old groups exist. Default delivery must start from frame zero.
        assert!(render(&changed, true, false) == (fresh.clone(), 0), "{scenes}: borrowed old tail");
        let mut histories = cache.keys(Kind::Encoded).into_iter().filter_map(|key| {
            let unit = cache.get_encoded(key)?;
            (unit.packets.len() == frames as usize).then_some((key, unit))
        });
        let (key, mut prefix) = histories.next().expect("missing complete edited movie");
        assert!(histories.next().is_none());

        // Replace the complete entry with a correctly sealed two-group prefix.
        // This defeats a reader that checks only the key, checksum and first IDR.
        let cut = 2 * interval as usize;
        prefix.packets.truncate(cut);
        assert!(cache.put_encoded(key, prefix, &ReadFiles::default(), cache.drop_generation(), std::time::SystemTime::now()));
        cache.flush();
        assert_eq!(cache.get_encoded(key).unwrap().packets.len(), cut);
        assert!(render(&changed, true, false) == (fresh.clone(), 0), "{scenes}: accepted partial history");
        assert!(render(&changed, true, false) == (fresh, frames), "{scenes}: failed to replay repaired history");

        // Positive control on the comparison-only route. The old tail really
        // was available, even though the product route rejected it.
        assert_eq!(render(&changed, true, true).1, u64::from(interval), "{scenes}: missing legacy suffix");
        assert!(render(&original, true, false) == (old.clone(), 0), "{scenes}: borrowed groups on undo");
        assert!(render(&original, true, false) == (old, frames), "{scenes}: lost complete undo history");
    }
}
