
// Additional tests from the earlier tails trial (c3d363e3ae).
/// Luma with detail that is nowhere the same, at the place `shows` gives for a sample; flat grey
/// where it gives none.
fn patches(w: usize, h: usize, shows: impl Fn(usize, usize) -> Option<(usize, usize)>) -> Vec<u16> {
    let detail = |x: usize, y: usize| ((y / 3 * 641 + x / 3) as u32).wrapping_mul(0x9e37_79b9).rotate_left(13).wrapping_mul(0x85eb_ca6b) >> 25;
    let luma = (0..w * h).map(|i| shows(i % w, i / w).map_or(90, |(x, y)| 40 + (detail(x, y) & 127) as u16));
    luma.chain(vec![128; w * h / 2]).collect()
}

/// The bytes of the last of `frames` as coded after the others, and as coded alone.
fn last_after_and_alone(w: usize, h: usize, frames: &[Vec<u16>]) -> (usize, usize) {
    let bytes = |frames: &[Vec<u16>]| encode(w, h, frames).0.len();
    let (before, last) = frames.split_at(frames.len() - 1);
    (bytes(frames) - bytes(before), bytes(last))
}

/// Something detailed that appears where all was flat is not coded worse for its flat surroundings.
#[test]
fn what_appears_costs_no_more_than_alone() {
    let (w, h) = (320, 256);
    let flat = patches(w, h, |_, _| None);
    let shown = patches(w, h, |x, y| ((140..180).contains(&x) && (140..180).contains(&y)).then_some((x, y)));
    let (after, alone) = last_after_and_alone(w, h, &[flat.clone(), flat, shown]);
    assert!(after <= alone + alone / 20, "{after} bytes, {alone} alone");
}

/// Small parts of a still picture that each move another way are found where they were.
#[test]
fn parts_that_move_apart_are_found() {
    let (w, h) = (320, 256);
    let still = patches(w, h, |x, y| Some((x, y)));
    // (one 16x16 block in each 64x64, from a place 16 samples away in one of four directions)
    let moved = patches(w, h, |x, y| {
        let part = (16..32).contains(&(x % 64)) && (16..32).contains(&(y % 64));
        let (dx, dy) = [(0, 16), (32, 16), (16, 0), (16, 32)][(x / 64 + y / 64) % 4];
        Some(if part { (x + dx - 16, y + dy - 16) } else { (x, y) })
    });
    let (after, alone) = last_after_and_alone(w, h, &[still, moved]);
    assert!(after * 20 < alone, "{after} bytes, {alone} alone");
}
