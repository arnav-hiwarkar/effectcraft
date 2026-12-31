//! Generated projects are original, tiny CPU scenes. The oracle holds the
//! first cold render under each key, even across non-adjacent revisions.

use std::collections::HashMap;

use effectcraft_project::FrameBlend;
use proptest::prelude::*;

use super::*;

fn graph(edges: &[(usize, i64, bool, bool)]) -> (Project, Vec<ItemId>) {
    let mut p = Project::default();
    let comp = || Comp::new(19, 13, FrameRate::FPS_30, at(6));
    let mut leaf = comp();
    let mut tile = solid(&mut p, &leaf, [0.9, 0.2, 0.1], 7, 5);
    tile.props.prop_mut("transform/position").unwrap().keys =
        [4.0, 9.0, 14.0].into_iter().enumerate().map(|(i, x)| Keyframe::new(at(2 * i as i64), Value::Vec3([x, 6.0, 0.0]))).collect();
    leaf.layers.push(tile);
    let mut nodes = vec![p.add_item("Tile", Label::Red, None, ItemKind::Comp(leaf.into()))];
    // Always follow the previous node and reuse an earlier node at a
    // different local time. Shrinking the edge list preserves acyclicity.
    for &(other, shift, blend, collapse) in edges {
        let mut branch = comp();
        branch.enable_frame_blending = blend;
        let mut instance = |item| build::layer(&mut p, &branch, "Copy", LayerSource::Comp { item }, (19, 13), Some(branch.duration));
        let main = instance(*nodes.last().unwrap());
        let mut echo = instance(nodes[other % nodes.len()]);
        echo.start_time = Tick(at(shift).0 / 2);
        echo.switches.collapse = collapse;
        echo.switches.frame_blend = FrameBlend::FrameMix;
        echo.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(45.0);
        branch.layers.extend([echo, main]);
        nodes.push(p.add_item("Branch", Label::Red, None, ItemKind::Comp(branch.into())));
    }
    (p, nodes)
}

fn edit(p: &mut Project, nodes: &[ItemId], (op, index, n): (u8, usize, i64)) {
    let leaf = nodes[0];
    let i = 1 + index % (nodes.len() - 1);
    let branch = nodes[i];
    match op {
        0 => prop(p, leaf, 0, "transform/position").keys[index % 3].value = Value::Vec3([n as f64 + 5.0, 8.0, 0.0]),
        1 => layer(p, leaf, 0).out_point = at(n),
        2 => layer(p, branch, 0).start_time = Tick(at(n - 3).0 / 2),
        3 => layer(p, branch, 0).source = LayerSource::Comp { item: nodes[n as usize % i] },
        4 => p.comp_mut(branch).unwrap().layers.swap(0, 1),
        5 => {
            let id = layer(p, branch, 1).id;
            layer(p, branch, 1).track_matte = None;
            layer(p, branch, 0).track_matte = Some(TrackMatte { layer: id, kind: MatteKind::AlphaInverted });
        }
        6 => p.comp_mut(branch).unwrap().enable_frame_blending = n % 2 == 0,
        // Ripple: the comp grows by what its top layer moves.
        8 => {
            let comp = p.comp_mut(branch).unwrap();
            comp.duration += at(n);
            let l = &mut comp.layers[0];
            l.start_time += at(n);
            l.in_point += at(n);
            l.out_point += at(n);
        }
        9 => layer(p, branch, 0).in_point = at(n),
        10 => layer(p, leaf, 0).switches.motion_blur = n % 2 == 0,
        11 => {
            let id = layer(p, branch, 1).id;
            layer(p, branch, 1).parent = None;
            layer(p, branch, 0).parent = Some(id);
        }
        // Reads the tile at the frame before.
        12 => {
            let mut tile = layer(p, leaf, 0).clone();
            tile.props.sub_mut("effects").unwrap().children.clear();
            if n % 2 == 0 {
                add_effect_200(p, &mut tile, "ec.time.echo", &[]);
            }
            *layer(p, leaf, 0) = tile;
        }
        _ => prop(p, branch, 0, "transform/opacity").value = Value::Scalar(15.0 * n as f64),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn repeat_dag_hits_match_cold_pixels(
        edges in prop::collection::vec((0usize..4, -3i64..4, any::<bool>(), any::<bool>()), 2..=4),
        edits in prop::collection::vec((0u8..13, 0usize..12, 0i64..7), 1..=6),
    ) {
        let (initial, nodes) = graph(&edges);
        let root = *nodes.last().unwrap();
        let mut p = initial.clone();
        let mut cache = HashMap::new();
        let mut original = Vec::new();
        for revision in 0..=edits.len() + 1 {
            if revision > edits.len() {
                p = initial.clone();
            } else if revision > 0 {
                edit(&mut p, &nodes, edits[revision - 1]);
            }
            let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
            let keys = FrameKeys::new(&r, root);
            // Reuse one memo across a seek, the duration boundary and a hold.
            for (slot, k) in [4, 0, 5, 1, 3, 2].into_iter().enumerate() {
                let key = r.frame_key(root, at(k), &keys).expect("bounded, expression-free DAG");
                let cold = r.comp_frame(root, at(k));
                if revision == 0 {
                    original.push(key);
                } else if revision > edits.len() {
                    prop_assert_eq!(key, original[slot], "undo at frame {}", k);
                }
                let (prior, time, image) = cache.entry(key).or_insert_with(|| (revision, k, cold.clone()));
                prop_assert!(*image == cold, "revision {} frame {} reused revision {} frame {}", revision, k, prior, time);
            }
        }
    }
}

/// H05 shadow replay. A fresh renderer always supplies the pixels. Even the
/// redo after process restart must reproduce both the saved key and RGBA bits.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn replay_nested_edit_histories() {
    use std::io::{Read, Seek, Write};
    use std::process::Command;

    const REPLAY: &str = "EFFECTCRAFT_DAG_REDO";
    const SEEK: [i64; 6] = [4, 0, 5, 1, 3, 2];
    let mut redo = std::env::var_os(REPLAY).map(|path| std::fs::File::open(path).unwrap());
    let mut saved = tempfile::NamedTempFile::new().unwrap();
    let mut shadow = HashMap::<u128, Vec<u8>>::new();
    let mut histories = 0;
    let mut changed = 0;
    let mut hits = 0;
    for seed in 0..64 {
        // Four half-frame offsets, with and without mixing. Distinct echo
        // opacities make all 64 starting contexts observable.
        let (mut a, nodes) = graph(&[(0, 1 + seed % 4, seed & 4 != 0, false)]);
        let root = nodes[1];
        prop(&mut a, root, 0, "transform/opacity").value = Value::Scalar(15.0 + seed as f64);

        // Unknown reads in a shared child must refuse the whole frame.
        let mut opaque = a.clone();
        prop(&mut opaque, nodes[0], 0, "transform/opacity").expr = Some(effectcraft_project::Expression { text: "value".into(), enabled: true });
        let r = Renderer::new(&opaque, &NoFootage, RenderOpts::default());
        assert!(r.frame_key(root, at(3), &FrameKeys::for_export(&r, root, 6)).is_none(), "seed {seed}");

        for op in ["keyframe", "trim", "slip", "matte", "opacity", "ripple", "in", "tick"] {
            let mut b = a.clone();
            match op {
                "keyframe" => edit(&mut b, &nodes, (0, seed as usize % 3, seed % 7)),
                "trim" => edit(&mut b, &nodes, (1, 0, 2 + seed % 4)),
                "slip" => edit(&mut b, &nodes, (2, 0, 2)),
                "matte" => edit(&mut b, &nodes, (5, 0, 0)),
                "opacity" => edit(&mut b, &nodes, (7, 0, 6)),
                "ripple" => edit(&mut b, &nodes, (8, 0, 1)),
                "in" => edit(&mut b, &nodes, (9, 0, 4)),
                "tick" => layer(&mut b, nodes[0], 0).in_point = Tick(1),
                _ => panic!("unknown edit in test fixture"),
            }
            let mut sample = |project: &Project, step: &str| {
                let r = Renderer::new(project, &NoFootage, RenderOpts::default());
                let plan = FrameKeys::for_export(&r, root, SEEK.len() as u64);
                SEEK.map(|k| {
                    let label = format!("seed {seed}, {op}, {step}, frame {k}");
                    let key = r.frame_key(root, at(k), &plan).expect(&label);
                    let fresh = r.comp_frame(root, at(k));
                    let pixels: Vec<_> = fresh
                        .width
                        .to_ne_bytes()
                        .into_iter()
                        .chain(fresh.height.to_ne_bytes())
                        .chain(fresh.data.iter().flatten().flat_map(|v| v.to_ne_bytes()))
                        .collect();
                    if let Some(prior) = shadow.get(&key) {
                        assert!(prior == &pixels, "stale hit: {label}");
                        hits += 1;
                    } else {
                        shadow.insert(key, pixels);
                    }
                    key
                })
            };
            histories += 1;
            if let Some(file) = &mut redo {
                for (k, key) in SEEK.into_iter().zip(sample(&b, "redo")) {
                    let mut prior = [0; 16];
                    file.read_exact(&mut prior).unwrap();
                    assert_eq!(key, u128::from_ne_bytes(prior), "miss after restart: seed {seed}, {op}, frame {k}");
                    let mut prior = vec![0; shadow[&key].len()];
                    file.read_exact(&mut prior).unwrap();
                    assert!(prior == shadow[&key], "stale after restart: seed {seed}, {op}, frame {k}");
                }
                continue;
            }

            let original = sample(&a, "seed");
            let edited = sample(&b, "edit");
            assert_eq!(sample(&a, "undo"), original, "miss on undo: seed {seed}, {op}");
            let heard = a.heard_layers().union(&b.heard_layers());
            let damage = b.dirty_spans(&a, root, &heard, false);
            let undo_damage = a.dirty_spans(&b, root, &heard, false);
            let mut witnessed = false;
            for (k, (old, new)) in SEEK.into_iter().zip(original.into_iter().zip(edited)) {
                // Mutant: omit the sole edit and use A's key at every seek.
                // It must return a wrong picture at least once per history.
                if shadow[&old] != shadow[&new] {
                    witnessed = true;
                    changed += 1;
                    for (step, spans) in [("edit", &damage), ("undo", &undo_damage)] {
                        assert!(
                            spans.as_ref().is_none_or(|spans| spans.iter().any(|&(s, e)| s <= at(k) && at(k) <= e)),
                            "missed {step} damage: seed {seed}, {op}, frame {k}"
                        );
                    }
                }
                saved.write_all(&new.to_ne_bytes()).unwrap();
                saved.write_all(&shadow[&new]).unwrap();
            }
            assert!(witnessed, "invisible edit: seed {seed}, {op}");
        }
    }
    assert!(histories >= 512);
    if let Some(mut file) = redo {
        assert_eq!(file.stream_position().unwrap(), file.metadata().unwrap().len());
        eprintln!("verified all redos");
        return;
    }
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::frame_key::dag::replay_nested_edit_histories", "--nocapture"])
        .env(REPLAY, saved.path())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&child.stderr);
    assert!(child.status.success() && log.contains("verified all redos"), "{log}");
    eprintln!("{histories} witnessed edits, {changed} changed frames, {hits} shadow hits before restart");
}
