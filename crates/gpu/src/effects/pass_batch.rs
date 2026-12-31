//! Plan one prefix at a time. The caller advances only after the dispatch succeeds.
const UNIFORM: usize = 5;
const LIMIT: usize = 12;

#[derive(Debug, PartialEq, Eq)]
pub enum Flush {
    Hazard,
    Capacity,
    End,
}

pub struct Batch {
    pub count: usize,
    pub flush: Flush,
    pub tail: Vec<f32>,
}

/// A missing grade is a hard boundary, including a mode or mask that cannot
/// use the single-input pixel kernel. Never inspect beyond the current batch.
pub fn plan(
    enabled: bool,
    grades: impl ExactSizeIterator<Item = Option<(u32, [[f32; 4]; 2])>>,
    tags: &mut [[u32; 4]; 4],
    uniform: &mut [[f32; 4]; 12],
) -> Batch {
    let limit = if enabled { LIMIT } else { UNIFORM };
    let mut batch = Batch { count: 0, flush: if grades.len() > limit { Flush::Capacity } else { Flush::End }, tail: Vec::new() };
    for (i, grade) in grades.take(limit).enumerate() {
        let Some((tag, pair)) = grade else {
            batch.flush = Flush::Hazard;
            break;
        };
        tags[1 + i / 4][i % 4] = tag;
        if i < UNIFORM {
            uniform[2 * i..2 * i + 2].copy_from_slice(&pair);
        } else {
            batch.tail.extend_from_slice(pair.as_flattened());
        }
        batch.count += 1;
    }
    batch
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grade(i: u32) -> (u32, [[f32; 4]; 2]) {
        (i + 1, [[i as f32; 4], [-(i as f32); 4]])
    }

    #[test]
    fn long_run_preserves_order_and_leaves_the_remainder_for_the_next_dispatch() {
        let mut tags = [[0; 4]; 4];
        let mut uniform = [[0.0; 4]; 12];
        let run = (0..13).map(|i| Some(grade(i)));
        let legacy = plan(false, run.clone(), &mut tags, &mut uniform);
        assert_eq!((legacy.count, legacy.flush), (5, Flush::Capacity));
        assert!(legacy.tail.is_empty());
        let batch = plan(true, run.clone(), &mut tags, &mut uniform);
        assert_eq!((batch.count, batch.flush), (12, Flush::Capacity));
        let values = uniform[..10].as_flattened().iter().chain(&batch.tail).copied().collect::<Vec<_>>();
        for (i, &tag) in tags[1..].as_flattened().iter().enumerate() {
            let (expected, pair) = grade(i as u32);
            assert_eq!(tag, expected);
            assert_eq!(&values[i * 8..i * 8 + 8], pair.as_flattened());
        }
        let rest = plan(true, run.skip(batch.count), &mut tags, &mut uniform);
        assert_eq!((rest.count, rest.flush), (1, Flush::End));
        assert_eq!(tags[1][0], grade(12).0);
    }

    #[test]
    fn hazard_stops_before_inspecting_later_passes() {
        for barrier in 0..12 {
            let run = (0..14).map(|i| {
                assert!(i <= barrier);
                (i != barrier).then(|| grade(i))
            });
            let batch = plan(true, run, &mut [[0; 4]; 4], &mut [[0.0; 4]; 12]);
            assert_eq!((batch.count, batch.flush), (barrier as usize, Flush::Hazard));
        }
    }
}
