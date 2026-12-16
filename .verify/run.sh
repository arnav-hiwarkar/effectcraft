set -uo pipefail
cat > /tmp/c3dump.rs <<'RSEOF'

#[test]
fn c3_dump_normal_strokes() {
    let out = std::env::var("C3_DUMP").unwrap();
    let rot = |l: &mut Layer, deg: f64, scale: f64| {
        l.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(deg);
        l.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([scale, scale, 100.0]);
    };
    let half_mask = |p: &mut Project, l: &mut Layer| {
        let mut next = p.next_id;
        let pts = vec![[0.5, 0.5], [39.5, 0.0], [39.3, 39.6], [0.0, 39.5]];
        let sp = ShapePath { in_tangents: vec![[0.0; 2]; 4], out_tangents: vec![[0.0; 2]; 4], vertices: pts, closed: true, feather: Vec::new() };
        let m = build::mask(&mut Ids(&mut next), "Mask 1", sp, MaskMode::Add, [255, 255, 0]);
        p.next_id = next;
        l.props.group_mut("masks").unwrap().children.push(m.into());
    };
    type Case = Box<dyn Fn(&mut Project, &Comp, &mut Layer)>;
    let cases: Vec<(&str, Option<[f32; 3]>, Case)> = vec![
        ("default-outside", Some([0.5; 3]), Box::new(|p: &mut Project, c: &Comp, l: &mut Layer| add(p, c, l, "stroke"))),
        ("center-opacity-fill", Some([0.3, 0.6, 0.2]), Box::new(|p: &mut Project, c: &Comp, l: &mut Layer| {
            add(p, c, l, "stroke");
            set(l, "stroke/position", Value::Enum(2));
            set(l, "stroke/size", Value::Scalar(7.0));
            set(l, "stroke/opacity", Value::Scalar(60.0));
            set(l, "stroke/color", Value::Color([0.1, 0.2, 0.9, 1.0]));
            set(l, "blendingOptions/advancedBlending/fillOpacity", Value::Scalar(40.0));
        })),
        ("aa-edges-overlay-shadow", Some([0.25, 0.22, 0.45]), Box::new(move |p: &mut Project, c: &Comp, l: &mut Layer| {
            half_mask(p, l);
            add(p, c, l, "colorOverlay");
            add(p, c, l, "innerShadow");
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(5.5));
        })),
        ("fill-zero-group", None, Box::new(move |p: &mut Project, c: &Comp, l: &mut Layer| {
            half_mask(p, l);
            add(p, c, l, "colorOverlay");
            add(p, c, l, "stroke");
            set(l, "stroke/position", Value::Enum(2));
            set(l, "blendingOptions/advancedBlending/fillOpacity", Value::Scalar(0.0));
        })),
        ("drop-glow-stroke-transparent", None, Box::new(|p: &mut Project, c: &Comp, l: &mut Layer| {
            add(p, c, l, "dropShadow");
            add(p, c, l, "outerGlow");
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(4.0));
        })),
        ("outer-bevel-stroke", Some([0.4; 3]), Box::new(|p: &mut Project, c: &Comp, l: &mut Layer| {
            add(p, c, l, "bevelEmboss");
            set(l, "bevelEmboss/style", Value::Enum(0));
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(6.0));
        })),
        ("rotated-scaled", Some([0.5; 3]), Box::new(move |p: &mut Project, c: &Comp, l: &mut Layer| {
            rot(l, 10.0, 130.0);
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(4.0));
        })),
    ];
    let mut bytes = Vec::new();
    for (name, bg, f) in &cases {
        let (p, cid) = scene([0.9, 0.85, 0.8], *bg, |p, c, l| f(p, c, l));
        let img = render(&p, cid);
        bytes.extend_from_slice(format!("{name}\n{} {}\n", img.width, img.height).as_bytes());
        for px in &img.data {
            for v in px {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    std::fs::write(out, bytes).unwrap();
}

#[test]
fn c3_probe_edges() {
    let turn = |l: &mut Layer| {
        l.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(10.0);
        l.props.prop_mut("transform/scale").unwrap().value = Value::Vec3([130.0, 130.0, 100.0]);
    };
    for mode in [0u32, 3] {
        let (p, cid) = scene([0.0, 1.0, 0.0], Some([0.0, 0.0, 1.0]), |p, c, l| {
            turn(l);
            add(p, c, l, "stroke");
            set(l, "stroke/size", Value::Scalar(4.0));
            set(l, "stroke/color", Value::Color([1.0, 0.0, 0.0, 1.0]));
            set(l, "stroke/blendMode", Value::Enum(mode));
        });
        let img = render(&p, cid);
        let n = img.data.iter().filter(|px| px[1].min(px[2]) > 0.02).count();
        let worst = img.data.iter().map(|px| px[1].min(px[2])).fold(0.0f32, f32::max);
        println!("PROBE stroke mode {mode} on a rotated scaled Normal layer: {n} pixels show layer and background together, worst {worst:.3}");
    }
    for rotated in [false, true] {
        let shadow = |knocks: bool| {
            let (p, cid) = scene([0.0, 1.0, 0.0], Some([0.0, 0.0, 1.0]), |p, c, l| {
                if rotated {
                    turn(l);
                }
                add(p, c, l, "dropShadow");
                set(l, "dropShadow/useGlobalLight", Value::Bool(false));
                set(l, "dropShadow/blendMode", Value::Enum(0));
                set(l, "dropShadow/color", Value::Color([1.0, 0.0, 0.0, 1.0]));
                set(l, "dropShadow/opacity", Value::Scalar(100.0));
                set(l, "dropShadow/distance", Value::Scalar(4.0));
                set(l, "dropShadow/size", Value::Scalar(0.0));
                set(l, "dropShadow/knocksOut", Value::Bool(knocks));
            });
            render(&p, cid)
        };
        let (on, off) = (shadow(true), shadow(false));
        let d: Vec<f32> = on.data.iter().zip(&off.data).map(|(a, b)| (0..4).map(|c| (a[c] - b[c]).abs()).fold(0.0, f32::max)).collect();
        let n = d.iter().filter(|v| **v > 0.02).count();
        let worst = d.iter().copied().fold(0.0f32, f32::max);
        println!("PROBE Normal Drop Shadow, rotated {rotated}: knocked out vs not differ at {n} pixels, worst {worst:.3}");
    }
}
RSEOF
cat > /tmp/c3cmp.py <<'PYEOF'
import struct, sys
def load(p):
    d = open(p, 'rb').read(); out = {}; i = 0
    while i < len(d):
        j = d.index(b'\n', i); name = d[i:j].decode(); k = d.index(b'\n', j + 1)
        w, h = map(int, d[j+1:k].split()); n = w * h * 4
        out[name] = struct.unpack('<%df' % n, d[k+1:k+1+n*4]); i = k + 1 + n * 4
    return out
a, b = load(sys.argv[1]), load(sys.argv[2])
for name in a:
    diffs = [abs(x - y) for x, y in zip(a[name], b[name])]
    big = sum(1 for v in diffs if v > 1/255)
    print(f"{name}: max |before-after| = {max(diffs):.2e}, values differing by more than 1/255: {big} of {len(diffs)}")
PYEOF
BASE=40a9e70bf3cf69671cec237faa132309f650643c
OUT=verify-out
PRODUCT="crates/render/src/styles.rs crates/render/src/layers.rs"
fail=0
step() { echo; echo "=== $* ==="; }
git log --oneline -3
touch $(git ls-files crates | grep "\.rs$")
step fmt
cargo fmt --check -p effectcraft-render -p effectcraft-gpu || fail=1
step clippy
cargo clippy -p effectcraft-render -p effectcraft-gpu --all-targets -- -D warnings 2>&1 | grep -E "^(warning|error)|-->|Finished" | head -60
[ "${PIPESTATUS[0]}" = 0 ] || fail=1
step green tests
cargo nextest run --no-fail-fast -p effectcraft-render -p effectcraft-gpu -p effectcraft-engine -E 'test(styles) | test(style) | test(stroke) | test(cache)' 2>&1 | grep -E "PASS|FAIL|Summary|panicked|assert" | tail -150
[ "${PIPESTATUS[0]}" = 0 ] || fail=1
shots() {
  local tag=$1
  cargo run -q -p effectcraft-ui-egui --example snapshot -- --empty --size 1400x900 --scale 1 --settle 2 --out $OUT/c3-$tag-ui.png \
    --step '{"method":"engine.execute","params":{"command":"comp.new","params":{"name":"Stroke","width":640,"height":360,"duration":2}}}' \
    --step '{"method":"engine.execute","params":{"command":"layer.newSolid","params":{"name":"Orange","color":"#e07a3f","width":640,"height":360}}}' \
    --step '{"method":"engine.execute","params":{"command":"layer.newSolid","params":{"name":"Teal band","color":"#2f9e8f","width":640,"height":120}}}' \
    --step '{"method":"engine.execute","params":{"command":"layer.newSolid","params":{"name":"Card","color":"#f4f1ea","width":240,"height":200}}}' \
    --step '{"method":"engine.execute","params":{"command":"layer.style.stroke","params":{}}}' \
    --step '{"method":"engine.execute","params":{"command":"prop.set","params":{"path":"layerStyles/stroke/size","value":24}}}' \
    --step '{"method":"engine.execute","params":{"command":"prop.set","params":{"path":"layerStyles/stroke/color","value":[0.2,0.4,1.0,1.0]}}}' \
    --step '{"method":"engine.execute","params":{"command":"prop.set","params":{"path":"layerStyles/stroke/blendMode","value":3}}}' \
    --step "{\"method\":\"render.frame\",\"params\":{\"path\":\"$PWD/$OUT/c3-$tag-multiply.png\"}}" \
    --step "{\"method\":\"snap\",\"params\":{\"path\":\"$OUT/c3-$tag-multiply-ui.png\"}}" \
    --step '{"method":"engine.execute","params":{"command":"prop.set","params":{"path":"layerStyles/stroke/blendMode","value":8}}}' \
    --step "{\"method\":\"render.frame\",\"params\":{\"path\":\"$PWD/$OUT/c3-$tag-screen.png\"}}" \
    --step "{\"method\":\"snap\",\"params\":{\"path\":\"$OUT/c3-$tag-screen-ui.png\"}}" \
    2>&1 | tail -20
}
dump() {
  cp crates/render/src/tests/styles.rs /tmp/styles-tests.rs
  cat /tmp/c3dump.rs >> crates/render/src/tests/styles.rs
  C3_DUMP=$PWD/$OUT/c3-$1.bin cargo nextest run --no-capture -p effectcraft-render -E 'test(c3_dump_normal_strokes) | test(c3_probe_edges)' 2>&1 | grep -E "PASS|FAIL|panicked|PROBE" | tail -12
  cp /tmp/styles-tests.rs crates/render/src/tests/styles.rs
}
step after: Normal stroke dump and screenshots
dump after
step red: product files from $BASE, tests kept
PRODUCT="crates/render/src/styles.rs crates/render/src/layers.rs crates/render/src/cache.rs"
git checkout $BASE -- $PRODUCT
git status --short
NEW='test(stroke_outside_blends_in_its_mode_and_keeps_normal_edges) | test(cached_styled_layers_keep_the_stroke_pass_and_its_mode) | test(a_layer_mode_change_never_serves_a_styled_body_made_for_the_other_mode) | test(a_normal_stroke_on_a_rotated_scaled_normal_layer_has_no_seam)'
cargo nextest run --no-fail-fast -p effectcraft-render -E "$NEW" 2>&1 | grep -E "PASS|FAIL|Summary|panicked|assert" | tail -30
cargo nextest run --no-fail-fast -p effectcraft-gpu -E 'test(layer_styles_collapsed_precomps_and_cpu_fallbacks)' 2>&1 | grep -E "PASS|FAIL|Summary|panicked" | tail -10
git checkout HEAD -- $PRODUCT
step red: styled cache key without the layer mode
git checkout $BASE -- crates/render/src/cache.rs
cargo nextest run --no-fail-fast -p effectcraft-render -E 'test(a_layer_mode_change_never_serves_a_styled_body_made_for_the_other_mode)' 2>&1 | grep -E "PASS|FAIL|Summary|panicked|assert|left|right" | tail -12
git checkout HEAD -- crates/render/src/cache.rs
step red: the outside of every stroke as a pass, HEAD~1
git checkout HEAD~1 -- crates/render/src/styles.rs
cargo nextest run --no-fail-fast -p effectcraft-render -E 'test(a_normal_stroke_on_a_rotated_scaled_normal_layer_has_no_seam)' 2>&1 | grep -E "PASS|FAIL|Summary|panicked|background shows" | tail -12
git checkout HEAD -- crates/render/src/styles.rs
git checkout $BASE -- $PRODUCT
step before: Normal stroke dump and screenshots
dump before
git checkout HEAD -- $PRODUCT
step Normal stroke on a Normal layer: before vs after
python3 /tmp/c3cmp.py $OUT/c3-before.bin $OUT/c3-after.bin
ls -la $OUT
echo "overall fail=$fail"
exit $fail
