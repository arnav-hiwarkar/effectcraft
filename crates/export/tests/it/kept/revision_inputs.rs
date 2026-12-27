use super::*;

#[test]
fn edited_avc_reuses_only_unchanged_inputs_and_encodes_one_fresh_history() {
    // Keep the switch and thread count local to this export test.
    if std::env::var_os("EFFECTCRAFT_REVISION_INPUTS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "kept::revision_inputs::edited_avc_reuses_only_unchanged_inputs_and_encodes_one_fresh_history", "--nocapture"])
            .env("EFFECTCRAFT_REVISION_INPUTS_CHILD", "1")
            .env("EFFECTCRAFT_TESSERA_REVISION_INPUTS", "1")
            .env("RAYON_NUM_THREADS", "2")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let (with_files, comp) = project(dir);
    let mut original = with_files.clone();
    original.comp_mut(comp).unwrap().layers.truncate(2);
    let changed = edited(&original, comp);
    let om = OutputModule { keyframe_interval: KEYINT, ..OutputModule::for_format(OutputFormat::H264) };
    let fresh = |p: &Project| run_with_policy(dir, (p, comp), &om, None, Policy::Default).0;
    let first = fresh(&original);
    let expected = fresh(&changed);
    assert_ne!(first, expected);

    let open = || DiskCache::open(dir.join("revision-cache"), 1 << 28).unwrap();
    let cache = open();
    // Tiny test frames must qualify independently of wall clock noise.
    cache.set_read_us_per_mb(0);
    assert!(run_with_policy(dir, (&original, comp), &om, Some(&cache), Policy::Default) == (first.clone(), 0));
    drop(cache);
    let cache = open();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let path = dir.join("revision.mp4");
    let path = path.to_str().unwrap();
    let render = |p: &Project, purge: bool| {
        let job = Job {
            project: p,
            footage: &MediaPool::new(),
            expr: None,
            accel: None,
            comp,
            settings: &settings,
            output: &om,
            path,
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
        };
        let report = export(&job, &mut |progress| {
            if purge && progress.done == FRAMES {
                let _ = cache.clear();
            }
            true
        })?;
        cache.flush();
        Ok::<_, ExportError>((std::fs::read(path).unwrap(), report.timing))
    };

    // The square changed at frames 8 and 9 only, inside a nominal GOP.
    let (bytes, timing) = render(&changed, false).unwrap();
    assert_eq!(bytes, expected[0]);
    assert_eq!(timing.reused_frames, 0);
    assert!(timing.encoder.contains(&format!("{} cached inputs re-encoded", FRAMES - 2)), "{}", timing.encoder);
    for (version, reference) in [(&changed, &expected), (&original, &first)] {
        let (bytes, timing) = render(version, false).unwrap();
        assert_eq!(bytes, reference[0]);
        assert_eq!(timing.reused_frames, FRAMES);
        assert!(!timing.encoder.contains("cached inputs"));
    }

    // Changing the backing solid affects every sample. Adding the file
    // layers makes even a self-contained-looking hold ineligible.
    let mut all = original.clone();
    let LayerSource::Solid { item } = all.comp(comp).unwrap().layers[1].source else { panic!() };
    let ItemKind::Solid(bar) = &mut all.item_mut(item).unwrap().kind else { panic!() };
    bar.color = [0.0, 1.0, 0.0];
    for version in [&all, &with_files, &edited(&with_files, comp)] {
        let (bytes, timing) = render(version, false).unwrap();
        assert_eq!(bytes, fresh(version)[0]);
        assert_eq!(timing.reused_frames, 0);
        assert!(!timing.encoder.contains("cached inputs"));
    }

    // This third square colour has no complete history. Its input hits
    // alone must keep the cache generation live through publication.
    let mut third = original.clone();
    let LayerSource::Solid { item } = third.comp(comp).unwrap().layers[0].source else { panic!() };
    let ItemKind::Solid(square) = &mut third.item_mut(item).unwrap().kind else { panic!() };
    square.color = [0.3, 0.8, 0.4];
    std::fs::write(path, b"old movie").unwrap();
    assert!(render(&third, true).unwrap_err().to_string().contains("source changed while replaying"));
    assert_eq!(std::fs::read(path).unwrap(), b"old movie");

    // A short, odd canvas is cropped to the coded size. Re-seal the
    // original planes with the same total length but a false chroma split.
    // The reader must render every miss even though each checksum passes.
    let mut short = original.clone();
    let scene = short.comp_mut(comp).unwrap();
    scene.duration = at(10);
    scene.width -= 1;
    scene.height -= 1;
    cache.set_read_us_per_mb(0);
    let (before, _) = render(&short, false).unwrap();
    let mut damaged = 0;
    for key in cache.keys(effectcraft_render::disk_cache::Kind::Encoded) {
        let mut unit = cache.get_encoded(key).unwrap();
        let [_, u, v] = unit.packets.as_mut_slice() else { continue };
        u.data.push(v.data.pop().unwrap());
        let files = effectcraft_render::reads::ReadFiles::default();
        assert!(cache.put_encoded(key, unit, &files, cache.drop_generation(), std::time::SystemTime::now()));
        damaged += 1;
    }
    assert!(damaged > 0);
    cache.flush();
    let next = edited(&short, comp);
    let (recovered, timing) = render(&next, false).unwrap();
    assert_ne!(before, recovered);
    assert_eq!(timing.reused_frames, 0);
    assert!(!timing.encoder.contains("cached inputs"));
    let _ = cache.clear();
    assert_eq!(recovered, render(&next, false).unwrap().0);
}
