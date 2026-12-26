use super::*;
use crate::credits::Pool;

// Private counters and real isolated byte pools keep parallel exports out
// of these schedules. No global limits or environment variables change.
fn dispatch<'a>(scheduler: &'a Scheduler, pool: &'static Pool, demand: &'static AtomicUsize) -> Result<Shard<'a>, Blocked> {
    scheduler.dispatch_with(demand, |bytes| pool.acquire(&[(scheduler.stage, bytes)], usize::MAX))
}

#[test]
fn saturated_low_priority_queue_still_yields_at_the_first_boundary() {
    static POOL: Pool = Pool::new(16);
    static DEMAND: AtomicUsize = AtomicUsize::new(0);
    let scheduler = Scheduler::new(Stage::Encode);
    scheduler.enqueue(1, Qos::Background, 16).unwrap();
    let first = dispatch(&scheduler, &POOL, &DEMAND).unwrap();
    for id in 2..CAPACITY as u64 {
        scheduler.enqueue(id, Qos::Speculative, 16).unwrap();
    }
    assert_eq!(scheduler.enqueue(0, Qos::Preview, 16), Err(Refusal::Full));
    scheduler.enqueue(0, Qos::Foreground, 16).unwrap();
    assert!(matches!(dispatch(&scheduler, &POOL, &DEMAND), Err(Blocked::Draining)));
    assert!(first.requeue());
    let foreground = dispatch(&scheduler, &POOL, &DEMAND).unwrap();
    assert_eq!(foreground.id(), 0);
    assert!(DEMAND.load(Ordering::Acquire) > 0);
    drop(foreground);
    assert_eq!(DEMAND.load(Ordering::Acquire), 0);
    assert_eq!(dispatch(&scheduler, &POOL, &DEMAND).unwrap().class(), Qos::Speculative);
}

#[test]
fn cancellation_removes_waiters_but_keeps_running_bytes_until_drain() {
    static POOL: Pool = Pool::new(32);
    static DEMAND: AtomicUsize = AtomicUsize::new(0);
    let scheduler = Scheduler::new(Stage::Write);
    scheduler.enqueue(1, Qos::Speculative, 24).unwrap();
    scheduler.enqueue(2, Qos::Preview, 16).unwrap();
    let writer = dispatch(&scheduler, &POOL, &DEMAND).unwrap();
    assert_eq!(writer.id(), 2);
    assert_eq!(scheduler.cancel(1), Cancel::Removed);
    assert_eq!(scheduler.cancel(2), Cancel::Draining);
    assert!(writer.cancelled());
    assert_eq!(scheduler.enqueue(2, Qos::Preview, 16), Err(Refusal::Duplicate));
    assert_eq!(POOL.receipt().live, writer.bytes());
    assert!(!writer.requeue());
    assert_eq!(POOL.receipt().live, 0);
    assert!(matches!(dispatch(&scheduler, &POOL, &DEMAND), Err(Blocked::Empty)));
}

#[test]
fn denied_polls_never_age_a_backlog_and_only_one_old_shard_can_cut_in() {
    static POOL: Pool = Pool::new(8);
    static DEMAND: AtomicUsize = AtomicUsize::new(0);
    let scheduler = Scheduler::new(Stage::Composite);
    scheduler.enqueue(1, Qos::Background, 4).unwrap();
    scheduler.enqueue(2, Qos::Speculative, 6).unwrap();
    scheduler.enqueue(3, Qos::Preview, 8).unwrap();
    scheduler.enqueue(4, Qos::Foreground, 8).unwrap();
    assert!(dispatch(&scheduler, &POOL, &DEMAND).unwrap().requeue());
    let held = POOL.acquire(&[(Stage::Composite, 8)], usize::MAX).unwrap();
    for _ in 0..=AGE_AFTER {
        assert!(matches!(dispatch(&scheduler, &POOL, &DEMAND), Err(Blocked::NoCredit)));
    }
    drop(held);
    let next = dispatch(&scheduler, &POOL, &DEMAND).unwrap();
    assert_eq!(next.class(), Qos::Foreground);
    assert!(next.requeue());

    let mut served = Vec::new();
    let mut previous_aged = false;
    for _ in 0..(usize::from(AGE_AFTER) + 1) * 4 {
        let shard = dispatch(&scheduler, &POOL, &DEMAND).unwrap();
        if shard.aged() {
            assert!(!previous_aged);
            served.push(shard.id());
        } else {
            assert_eq!(shard.class(), Qos::Foreground);
        }
        previous_aged = shard.aged();
        assert!(shard.requeue());
        if served.len() == 3 {
            break;
        }
    }
    assert_eq!(served, [1, 2, 3]);
}

#[test]
fn oversized_idle_work_can_be_bypassed_but_foreground_keeps_headroom() {
    static POOL: Pool = Pool::new(12);
    static DEMAND: AtomicUsize = AtomicUsize::new(0);
    let scheduler = Scheduler::new(Stage::Convert);
    scheduler.enqueue(1, Qos::Preview, 18).unwrap();
    scheduler.enqueue(2, Qos::Background, 6).unwrap();
    scheduler.enqueue(3, Qos::Foreground, 12).unwrap();
    let held = POOL.acquire(&[(Stage::Convert, 6)], usize::MAX).unwrap();
    assert!(matches!(dispatch(&scheduler, &POOL, &DEMAND), Err(Blocked::NoCredit)));
    drop(held);
    assert_eq!(dispatch(&scheduler, &POOL, &DEMAND).unwrap().id(), 3);
    scheduler.enqueue(4, Qos::Speculative, 6).unwrap();
    for _ in 0..=AGE_AFTER {
        let shard = dispatch(&scheduler, &POOL, &DEMAND).unwrap();
        if shard.id() == 2 {
            assert!(shard.aged());
            break;
        }
        assert!(shard.requeue());
    }
    assert_eq!(scheduler.cancel(2), Cancel::Unknown, "the background shard should have drained");
    assert_eq!(scheduler.cancel(1), Cancel::Removed);
}

#[test]
fn foreground_arriving_during_acquisition_rolls_back_the_whole_grant() {
    static POOL: Pool = Pool::new(20);
    static DEMAND: AtomicUsize = AtomicUsize::new(0);
    let scheduler = Scheduler::new(Stage::Decode);
    scheduler.enqueue(7, Qos::Speculative, 20).unwrap();
    let mut first = None;
    let result = scheduler.dispatch_with(&DEMAND, |bytes| {
        let permit = POOL.acquire(&[(Stage::Decode, bytes)], usize::MAX);
        first = Some(Foreground::register(&DEMAND));
        permit
    });
    assert!(matches!(result, Err(Blocked::ForegroundActive)));
    assert_eq!(POOL.receipt().live, 0);
    let nested = Foreground::register(&DEMAND);
    drop(first);
    assert!(matches!(dispatch(&scheduler, &POOL, &DEMAND), Err(Blocked::ForegroundActive)));
    drop(nested);
    assert_eq!(dispatch(&scheduler, &POOL, &DEMAND).unwrap().id(), 7);
}
