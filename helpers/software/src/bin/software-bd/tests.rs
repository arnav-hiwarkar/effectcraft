use super::*;

fn experiment(helper: &str, with_controls: bool) -> Corpus {
    let args = [helper.to_owned(), "a".repeat(40), "b".repeat(64)];
    let run = Run::parse(&args).unwrap();
    let mut corpus = Corpus::new(&run);
    for (i, scene) in SCENES.into_iter().enumerate() {
        let prefix = format!("{}\t{}\t{scene}\t{i:064x}", run.head, run.manifest);
        for level in (0..5).rev() {
            let target = if helper == "kvazaar-holds" { 30 + level * 15 } else { 100 << level };
            let q = 30 + level;
            for (name, bytes, us) in [(run.baseline, 2000 << level, 400), (helper, 1000 << level, 100)] {
                // Two outliers must not move the median of the five cold runs.
                let row = format!("{prefix}\t{name}\tverified\t{target}\t{bytes}\t{q}\t{q}\t{q}\t{us}\t900\t{us}\t10\t{us}");
                corpus.add(&run, &row).unwrap();
            }
        }
    }
    if with_controls {
        for (i, scene) in REFUSALS.into_iter().enumerate() {
            corpus.add(&run, &format!("{}\t{}\t{scene}\t{:064x}\t{helper}\tdeclined", run.head, run.manifest, 20 + i)).unwrap();
        }
    }
    corpus
}

#[test]
fn a_full_win_needs_negative_controls_and_an_eligible_curve_for_every_plane() {
    assert_eq!(evaluate(experiment("aom-av1", true), Mode::Promotion), Verdict::Pass);
    assert_eq!(evaluate(experiment("aom-av1", false), Mode::Promotion), Verdict::Hold);
    let mut reused = experiment("aom-av1", true);
    reused.refused.insert("alpha".into(), reused.scenes["title"].case.clone());
    assert_eq!(evaluate(reused, Mode::Promotion), Verdict::Hold);
    let mut corpus = experiment("kvazaar", true);
    let scene = corpus.scenes.get_mut("title").unwrap();
    for point in &mut scene.candidate {
        point.quality[1] -= 10.0;
    }
    assert_eq!(evaluate(corpus, Mode::Promotion), Verdict::Hold);
}

#[test]
fn one_dominated_scene_survives_a_strong_geometric_mean() {
    let mut corpus = experiment("kvazaar", true);
    let scene = corpus.scenes.get_mut("heavy").unwrap();
    for point in &mut scene.candidate {
        point.micros = point.micros.map(|t| t * 5);
        point.bytes *= 3;
    }
    assert_eq!(evaluate(corpus, Mode::Promotion), Verdict::Kill);
}

#[test]
fn faster_and_smaller_at_every_knot_can_still_cost_more_between_knots() {
    let mut corpus = experiment("kvazaar", true);
    let scene = corpus.scenes.get_mut("footage4k").unwrap();
    scene.base.sort_by_key(|p| p.target);
    scene.candidate.sort_by_key(|p| p.target);
    scene.base.truncate(4);
    scene.candidate.truncate(4);
    for (point, bytes) in scene.candidate.iter_mut().zip([99, 199, 210, 790]) {
        point.bytes = 20 * bytes;
        point.micros = Some(40);
    }
    assert!(scene.candidate.iter().zip(&scene.base).all(|(b, a)| b.bytes < a.bytes));
    let delta = curve::compare(&scene.base, &scene.candidate, 0).unwrap();
    assert!(delta.rate.mean_log < 0.0);
    // Independent SciPy PchipInterpolator of log bytes, maximized on [30, 33].
    assert!((100.0 * delta.rate.peak_log.exp_m1() - 11.669842675282446).abs() < 1e-9);
    assert!((delta.rate.peak_quality - 30.57534969).abs() < 1e-6);
    assert_eq!(evaluate(corpus, Mode::Promotion), Verdict::Hold);
}

#[test]
fn a_tenfold_average_cannot_hide_one_slow_delivery_quality() {
    let mut corpus = experiment("aom-av1", true);
    let scene = corpus.scenes.get_mut("short").unwrap();
    for point in &mut scene.candidate {
        point.micros = Some(if point.target == 400 { 800 } else { 4 });
    }
    scene.base.sort_by_key(|p| p.target);
    scene.candidate.sort_by_key(|p| p.target);
    let time = scene.compare(0, true).unwrap().time.unwrap();
    assert!((-time.mean_log).exp() > 10.0);
    assert!((time.peak_log.exp() - 2.0).abs() < 1e-10);
    assert!((time.peak_quality - scene.candidate[2].quality[0]).abs() < 1e-10);
    assert_eq!(evaluate(corpus, Mode::Promotion), Verdict::Hold);
}

#[test]
fn fallback_and_unpaired_measurements_cannot_enter_a_curve() {
    let args = ["aom-av1".into(), "a".repeat(40), "b".repeat(64)];
    let run = Run::parse(&args).unwrap();
    let mut corpus = Corpus::new(&run);
    let row = format!("{}\t{}\tdemo\t{}\taom-av1\tverified\t100\t400\t30\t31\t32\t1\t2\t3\t4\t5", run.head, run.manifest, "c".repeat(64));
    corpus.add(&run, &row).unwrap();
    for bad in [
        row.replace("verified", "fallback"),
        row.replace("aom-av1", "craft-hevc"),
        row.replace(run.head, &"d".repeat(40)),
        row.replace(run.manifest, &"e".repeat(64)),
        row.replace(&"c".repeat(64), &"f".repeat(64)),
    ] {
        assert!(corpus.add(&run, &bad).is_err());
    }
}

fn quality_experiment(run: &Run<'_>) -> Corpus {
    let mut corpus = Corpus::new(run);
    for (i, scene) in SCENES.into_iter().enumerate() {
        let prefix = format!("{}\t{}\t{scene}\t{i:064x}", run.head, run.manifest);
        for level in 0..6 {
            let q = f64::from(level);
            for route in [run.baseline, run.helper] {
                let size = if scene.ends_with("4k") { "3840\t2160" } else { "128\t128" };
                let row = format!("{prefix}\t{route}\tverified\t{}\t{}\t{size}\t2\tref\tdecoded", 100 << level, 2000 << level);
                if scene.ends_with("4k") {
                    assert!(corpus.add_with(run, &row.replace(size, "128\t128"), |_, _| panic!("false UHD admitted")).is_err());
                }
                corpus.add_with(run, &row, |_, _| Ok(vec![30.0 + q, 32.0 + q, 34.0 + q, 80.0 + q, q - 2.0])).unwrap();
                assert!(corpus.add_with(run, &row.replace("ref", "other"), |_, _| panic!("changed input admitted")).is_err());
            }
        }
    }
    for (i, scene) in REFUSALS.into_iter().enumerate() {
        corpus.add(run, &format!("{}\t{}\t{scene}\t{:064x}\t{}\tdeclined", run.head, run.manifest, 20 + i, run.helper)).unwrap();
    }
    corpus
}

#[test]
fn av1_quality_only_requires_matching_requests_and_perceptual_coverage() {
    for (base, candidate) in
        [("craft-av1", "ffmpeg-shm-rt8"), ("ffmpeg-aom-rt8", "ffmpeg-shm-rt8"), ("aom-av1-rt10-screen", "trial"), ("base", "ffmpeg-aom-rt8")]
    {
        let args = ["--quality".into(), base.into(), candidate.into(), "a".repeat(40), "b".repeat(64)];
        let run = Run::parse(&args).unwrap();
        let mut corpus = quality_experiment(&run);
        // Ordering and achieved payloads can differ. Requested targets must match.
        let points = &mut corpus.scenes.get_mut("moving").unwrap().candidate;
        for point in points.iter_mut() {
            point.bytes /= 2;
        }
        points.reverse();
        assert_eq!(evaluate(corpus.clone(), run.mode), Verdict::Pass);

        let mut shifted = corpus.clone();
        shifted.scenes.get_mut("moving").unwrap().candidate[2].target += 1;
        assert_eq!(evaluate(shifted, run.mode), Verdict::Hold);

        let mut missing = corpus.clone();
        missing.scenes.get_mut("moving").unwrap().candidate.remove(2);
        assert_eq!(evaluate(missing, run.mode), Verdict::Hold);

        // Five common VMAF knots remain, all at the bottom of one ladder.
        corpus.scenes.get_mut("moving").unwrap().candidate[0].quality[3] = 98.0;
        assert_eq!(evaluate(corpus, run.mode), Verdict::Hold);
    }
}

#[test]
fn a_single_perceptual_regression_vetoes_equal_psnr_without_timing_claims() {
    let args = ["--quality".into(), "base".into(), "trial".into(), "a".repeat(40), "b".repeat(64)];
    let run = Run::parse(&args).unwrap();
    let mut corpus = quality_experiment(&run);
    assert_eq!(evaluate(corpus.clone(), run.mode), Verdict::Pass);
    for index in [3, 4] {
        let mut worse = corpus.clone();
        for point in &mut worse.scenes.get_mut("title").unwrap().candidate {
            point.quality[index] -= 1.0;
        }
        assert_eq!(evaluate(worse, run.mode), Verdict::Regression);
    }
    // A single local VMAF loss at a measured knot amid wins on both sides.
    let mut crossing = corpus.clone();
    let scene = crossing.scenes.get_mut("moving").unwrap();
    for (point, shift) in scene.candidate.iter_mut().zip([0.0, 0.4, -0.1, 0.4, 0.4, 0.0]) {
        point.quality[3] += shift;
    }
    let delta = curve::compare(&scene.base, &scene.candidate, 3).unwrap();
    assert!(delta.rate.mean_log < 0.0 && delta.rate.peak_log > 0.0);
    assert_eq!(evaluate(crossing, run.mode), Verdict::Hold);

    corpus.scenes.get_mut("moving4k").unwrap().base.truncate(3);
    assert_eq!(evaluate(corpus, run.mode), Verdict::Hold);
}

#[test]
fn intra_screen_holds_an_unpaired_target_and_kills_a_fast_but_expensive_plane() {
    let corpus = experiment("kvazaar-intra", true);
    assert_eq!(evaluate(corpus.clone(), Mode::Intra), Verdict::Pass);
    let mut sparse = corpus.clone();
    sparse.scenes.get_mut("cards").unwrap().candidate.pop();
    // Four overlapping points remain, but the missing pair must block promotion.
    assert_eq!(evaluate(sparse, Mode::Intra), Verdict::Hold);
    let mut larger = corpus;
    for p in &mut larger.scenes.get_mut("moving4k").unwrap().candidate {
        p.bytes *= 2;
        p.quality[2] -= 0.2;
    }
    // A 0.2 dB shift costs 2^0.2 - 1 at the same V PSNR on this ladder.
    assert_eq!(evaluate(larger, Mode::Intra), Verdict::IntraPenalty);
}

#[test]
fn intra_screen_cannot_mix_delivery_or_inter_baselines() {
    let args = ["kvazaar-intra".into(), "a".repeat(40), "b".repeat(64)];
    let run = Run::parse(&args).unwrap();
    let mut corpus = Corpus::default();
    for route in ["craft-hevc", "kvazaar", "kvazaar-wpp"] {
        let row = format!("{}\t{}\tdemo\t{}\t{route}\tverified\t100\t400\t30\t31\t32\t1\t2\t3\t4\t5", run.head, run.manifest, "c".repeat(64));
        assert!(corpus.add(&run, &row).is_err());
    }
}

#[test]
fn av1_recipes_cannot_share_points_or_lose_a_target() {
    for helper in [
        "ffmpeg-aom-rt8",
        "ffmpeg-shm-rt8",
        "aom-av1-rt10",
        "aom-av1-rt10-loop",
        "aom-av1-good6",
        "aom-av1-rt8-screen",
        "aom-av1-rt10-screen",
        "aom-av1-rt10-auto",
        "aom-av1-good6-screen",
    ] {
        assert_eq!(evaluate(experiment(helper, true), Mode::Promotion), Verdict::Pass);
        let args = [helper.into(), "a".repeat(40), "b".repeat(64)];
        let run = Run::parse(&args).unwrap();
        let row = format!("{}\t{}\tdemo\t{}\taom-av1\tverified\t100\t400\t30\t31\t32\t1\t2\t3\t4\t5", run.head, run.manifest, "c".repeat(64));
        assert!(Corpus::new(&run).add(&run, &row).is_err());
        let mut lost = experiment(helper, true);
        lost.scenes.get_mut("moving4k").unwrap().candidate.remove(2);
        assert_eq!(evaluate(lost, Mode::Promotion), Verdict::Hold);
    }
}

#[test]
fn crowded_av1_points_cannot_hide_a_chroma_tail() {
    let mut corpus = experiment("aom-av1-good6", true);
    let scene = corpus.scenes.get_mut("footage").unwrap();
    // Four shared points remain, but they describe only a small part of V.
    scene.candidate[0].quality[2] += 15.0;
    assert_eq!(evaluate(corpus, Mode::Promotion), Verdict::Hold);
}

#[test]
fn screen_control_requires_the_matching_speed_reference_and_cold_times() {
    for (helper, base) in [
        ("aom-av1-rt8-screen", "aom-av1"),
        ("aom-av1-rt10-screen", "aom-av1-rt10"),
        ("aom-av1-rt10-auto", "aom-av1-rt10"),
        ("aom-av1-good6-screen", "aom-av1-good6"),
    ] {
        let args = ["--screen-control".into(), helper.into(), "a".repeat(40), "b".repeat(64)];
        let run = Run::parse(&args).unwrap();
        let mut corpus = Corpus::new(&run);
        let row = format!("{}\t{}\ttitle\t{}\t{base}\tverified\t100\t400\t128\t128\t2\tref\tdecoded", run.head, run.manifest, "c".repeat(64));
        assert!(corpus.add_with(&run, &row, |_, _| panic!("missing timings admitted")).is_err());
        let timed = format!("{row}\t100\t101\t1\t900\t102");
        let wrong = timed.replace(base, "aom-av1-rt10-loop");
        assert!(corpus.add_with(&run, &wrong, |_, _| panic!("loop admitted as control")).is_err());
        corpus.add_with(&run, &timed, |_, _| Ok(vec![32.0, 34.0, 36.0, 80.0, 50.0])).unwrap();
        assert_eq!(corpus.scenes["title"].base[0].micros, Some(101));
    }
}

#[test]
fn faster_footage_cannot_substitute_for_matched_vmaf_graphics_evidence() {
    let mut corpus = experiment("aom-av1-rt10-screen", true);
    for pair in corpus.scenes.values_mut() {
        for p in pair.base.iter_mut().chain(&mut pair.candidate) {
            let q = p.quality[0];
            p.quality.extend([q + 50.0, q + 20.0]);
        }
    }
    for name in ["title", "cards"] {
        let pair = corpus.scenes.get_mut(name).unwrap();
        pair.candidate.clone_from(&pair.base);
    }
    let mode = Mode::ScreenControl;
    assert_eq!(evaluate(corpus.clone(), mode), Verdict::ScreenMiss);
    for p in &mut corpus.scenes.get_mut("title").unwrap().candidate {
        p.bytes = p.bytes * 9 / 10;
    }
    // A byte saving alone cannot qualify a graphics scene for a speed claim.
    assert_eq!(evaluate(corpus.clone(), mode), Verdict::ScreenMiss);
    for p in &mut corpus.scenes.get_mut("cards").unwrap().candidate {
        p.micros = Some(300);
    }
    assert_eq!(evaluate(corpus.clone(), mode), Verdict::ScreenMiss);
    for p in &mut corpus.scenes.get_mut("title").unwrap().candidate {
        p.micros = Some(300);
    }
    assert_eq!(evaluate(corpus.clone(), mode), Verdict::ScreenSignal);
    for p in &mut corpus.scenes.get_mut("title").unwrap().candidate {
        p.quality[3] -= 1.0;
    }
    assert_eq!(evaluate(corpus, mode), Verdict::Hold);
}

#[test]
fn held_proxy_sweeps_use_quality_targets_and_require_shared_delivery_coverage() {
    let mut corpus = experiment("kvazaar-holds", true);
    assert_eq!(evaluate(corpus.clone(), Mode::Intra), Verdict::Pass);
    corpus.scenes.get_mut("cards4k").unwrap().candidate[0].quality[0] += 12.0;
    assert_eq!(evaluate(corpus, Mode::Intra), Verdict::Hold);
    let args = ["kvazaar-holds".into(), "a".repeat(40), "b".repeat(64)];
    let run = Run::parse(&args).unwrap();
    let row = format!("{}\t{}\tdemo\t{}\tkvazaar-holds\tverified\t8000\t400\t30\t31\t32\t1\t2\t3\t4\t5", run.head, run.manifest, "c".repeat(64));
    assert!(Corpus::new(&run).add(&run, &row).is_err());
}

#[test]
fn screen_comparisons_require_the_same_targets_and_the_actual_recipe() {
    for helper in ["kvazaar-screen", "kvazaar-screen-loop"] {
        let args = [helper.into(), "a".repeat(40), "b".repeat(64)];
        let run = Run::parse(&args).unwrap();
        let mut corpus = experiment(helper, true);
        let row = format!("{}\t{}\tdemo\t{}\tkvazaar\tverified\t8000\t400\t30\t31\t32\t1\t2\t3\t4\t5", run.head, run.manifest, "0".repeat(64));
        assert!(corpus.add(&run, &row).is_err());
        assert_eq!(evaluate(corpus.clone(), run.mode), Verdict::Pass);
        corpus.scenes.get_mut("cards4k").unwrap().candidate[2].target += 1;
        assert_eq!(evaluate(corpus, run.mode), Verdict::Hold);
    }
}

#[test]
fn ffmpeg_hevc_needs_paired_targets_and_cannot_score_main10_as_i420() {
    let mut corpus = experiment("ffmpeg-x265", true);
    assert_eq!(evaluate(corpus.clone(), Mode::Promotion), Verdict::Pass);
    corpus.scenes.get_mut("short").unwrap().candidate.remove(1);
    assert_eq!(evaluate(corpus, Mode::Promotion), Verdict::Hold);
    for (base, candidate) in [("craft-hevc", "ffmpeg-x265-10"), ("ffmpeg-x265-10", "trial")] {
        let args = ["--quality".into(), base.into(), candidate.into(), "a".repeat(40), "b".repeat(64)];
        assert!(Run::parse(&args).is_err());
    }
}
