//! Packet eligibility and binding a completed stage to the next queue
//! slot are separate decisions. A compatible container cannot vouch for
//! a different render snapshot at publication.

use super::{Cx, OutputFormat, OutputModule, Report, StagedMovie, WebmVideoCodec, compatible};
use crate::kept::identity::{Case, Change};

#[test]
fn identity_fuzz_fanout_rechecks_the_full_snapshot_and_the_video_projection() {
    let base = Case::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy.mp4");
    let path = path.to_str().unwrap();
    let leader = base.job();
    let cx = Cx::new(&leader);
    let report = Report { path: path.into(), ..Default::default() };
    let (writer, stage) = StagedMovie::open(&cx, report, &base.output).unwrap();
    let matches = |case: &Case| {
        let mut slot = case.job();
        slot.path = path;
        stage.matches_slot(&slot)
    };
    let mut webm = OutputModule { format: OutputFormat::WebM, webm_codec: WebmVideoCodec::Av1, ..base.output.clone() };
    webm.audio_sample_rate = 44_100;
    webm.name = "Companion".into();
    assert!(compatible(&base.output, &webm));
    assert!(matches(&base));
    let mut count = 0;
    base.mutations(|kind, field, n, edited| {
        if kind == Change::Implementation {
            return;
        }
        assert!(!matches(edited), "fanout accepted a changed queue slot for {field} {n}");
        if kind == Change::Output {
            assert!(!compatible(&edited.output, &webm), "fanout would mirror different video for {field} {n}");
        }
        count += 1;
    });
    assert!(count >= 200);
    assert!(matches(&base));
    assert!(!stage.matches_slot(&leader), "same snapshot, wrong destination");
    drop(writer);
    drop(stage);
    assert!(!std::path::Path::new(path).exists());
}
