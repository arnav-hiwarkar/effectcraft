//! One bounded trace per fixed-lane mux batch. A stall is demand for an
//! empty lane (including cold starts). It includes rendering and encoding
//! the pass, not just time blocked on another thread. Set EFFECTCRAFT_GOP_TRACE=1
//! and capture the effectcraft_export info message body as trace-event JSON.

use std::collections::VecDeque;

use serde_json::{Value, json};
use web_time::Instant;

const LIMIT: usize = 1024;

#[derive(Default)]
struct Queue {
    initial: usize,
    depth: usize,
    peak: usize,
    hits: u64,
    stalls: u64,
    wait_us: u128,
}

struct Demand {
    lane: usize,
    frame: u64,
    start_us: u128,
    signature: &'static str,
}

// Store only fixed-size observations while the scheduler holds a reservation.
enum Event {
    Depth { lane: usize, depth: usize, ts: u128 },
    Span { demand: Demand, dur: u128 },
}

impl Event {
    fn json(&self) -> Value {
        match self {
            Self::Depth { lane, depth, ts } => json!({
                "ph": "C", "name": format!("ready_packets_{lane}"), "pid": 1, "tid": lane,
                "id": lane, "ts": ts, "args": {"depth": depth}
            }),
            Self::Span { demand, dur } => json!({
                "ph": "X", "name": "gop_demand", "pid": 1, "tid": demand.lane,
                "ts": demand.start_us, "dur": dur,
                "args": {"frame": demand.frame, "signature": demand.signature}
            }),
        }
    }
}

pub(super) struct Trace {
    origin: Instant,
    first: u64,
    queues: Vec<Queue>,
    pending: Option<Demand>,
    events: Vec<Event>,
    dropped: usize,
    pub(super) complete: bool,
}

impl Trace {
    pub(super) fn enabled<T>(first: u64, ready: &[VecDeque<T>]) -> Option<Self> {
        (std::env::var_os("EFFECTCRAFT_GOP_TRACE").is_some_and(|v| v == "1") && log::log_enabled!(target: "effectcraft_export", log::Level::Info))
            .then(|| Self::new(first, ready.iter().map(VecDeque::len)))
    }

    fn new(first: u64, depths: impl Iterator<Item = usize>) -> Self {
        let queues = depths.map(|depth| Queue { initial: depth, peak: depth, depth, ..Queue::default() }).collect();
        let mut trace = Self { origin: Instant::now(), first, queues, pending: None, events: Vec::new(), dropped: 0, complete: false };
        for lane in 0..trace.queues.len() {
            trace.record(Event::Depth { lane, depth: trace.queues[lane].depth, ts: 0 });
        }
        trace
    }

    pub(super) fn depth(&mut self, lane: usize, depth: usize) {
        let queue = &mut self.queues[lane];
        queue.hits += u64::from(depth < queue.depth);
        queue.depth = depth;
        queue.peak = queue.peak.max(depth);
        self.record(Event::Depth { lane, depth, ts: self.origin.elapsed().as_micros() });
    }

    pub(super) fn begin(&mut self, lane: usize, frame: u64, full: bool, denied: bool) {
        let signature = if full {
            "packet_watermark"
        } else if denied {
            "shared_budget_denied"
        } else {
            "ready_empty"
        };
        self.pending = Some(Demand { lane, frame, start_us: self.origin.elapsed().as_micros(), signature });
    }

    pub(super) fn end(&mut self) {
        let Some(demand) = self.pending.take() else { return };
        let dur = self.origin.elapsed().as_micros() - demand.start_us;
        let queue = &mut self.queues[demand.lane];
        queue.stalls += 1;
        queue.wait_us += dur;
        self.record(Event::Span { demand, dur });
    }

    fn record(&mut self, event: Event) {
        if self.events.len() < LIMIT {
            self.events.push(event);
        } else {
            self.dropped += 1;
        }
    }

    fn report(&mut self) -> Value {
        let interrupted = self.pending.is_some();
        self.end();
        let lanes: Vec<_> = self
            .queues
            .iter()
            .map(|q| {
                json!({
                    "initial": q.initial, "peak": q.peak, "before_cleanup": q.depth,
                    "hits": q.hits, "stalls": q.stalls, "wait_us": q.wait_us
                })
            })
            .collect();
        let mut report = json!({"otherData": {
            "first_frame": self.first, "complete": self.complete, "interrupted_demand": interrupted,
            "dropped_events": self.dropped, "lanes": lanes
        }});
        report["traceEvents"] = Value::Array(self.events.iter().map(Event::json).collect());
        report
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        log::info!(target: "effectcraft_export", "{}", self.report());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carried_packets_and_refills_are_counted_only_on_their_own_lane() {
        let mut trace = Trace::new(7, [1, 0].into_iter());
        trace.depth(0, 0);
        trace.begin(0, 8, false, false);
        trace.depth(1, 1);
        trace.end();
        trace.depth(1, 0);
        trace.complete = true;
        let report = trace.report();
        let lanes = &report["otherData"]["lanes"];
        assert_eq!(lanes[0]["peak"], lanes[0]["initial"]);
        assert_eq!(lanes[1]["peak"], 1);
        assert_eq!(lanes[0]["hits"], 1);
        assert_eq!(lanes[1]["hits"], 1);
        assert_eq!(lanes[1]["stalls"], 0);
        let events = report["traceEvents"].as_array().unwrap();
        let span = events.iter().find(|e| e["ph"] == "X").unwrap();
        assert_eq!(span["args"]["frame"], 8);
        assert_eq!(span["args"]["signature"], "ready_empty");
        assert_eq!(lanes[0]["wait_us"], span["dur"]);
        let depths: Vec<_> = events.iter().filter(|e| e["ph"] == "C" && e["tid"] == 1).map(|e| e["args"]["depth"].as_u64().unwrap()).collect();
        assert_eq!(depths, [0, 1, 0]);
    }

    #[test]
    fn interruption_closes_the_pending_span_and_preserves_the_pressure_reason() {
        let mut trace = Trace::new(0, [0].into_iter());
        trace.begin(0, 0, true, false);
        trace.end();
        trace.begin(0, 1, false, true);
        let report = trace.report();
        let data = &report["otherData"];
        assert_eq!(data["complete"], false);
        assert_eq!(data["interrupted_demand"], true);
        assert_eq!(data["lanes"][0]["stalls"], 2);
        let signatures: Vec<_> = report["traceEvents"].as_array().unwrap().iter().filter_map(|e| e["args"]["signature"].as_str()).collect();
        assert_eq!(signatures, ["packet_watermark", "shared_budget_denied"]);
    }

    #[test]
    fn event_limit_does_not_truncate_queue_totals() {
        let mut trace = Trace::new(0, [0].into_iter());
        for k in 0..=LIMIT {
            trace.begin(0, k as u64, false, false);
            trace.end();
        }
        let report = trace.report();
        let kept = report["traceEvents"].as_array().unwrap().len();
        assert_eq!(kept, LIMIT);
        assert_eq!(report["otherData"]["lanes"][0]["stalls"], LIMIT + 1);
        assert_eq!(report["otherData"]["dropped_events"], LIMIT + 2 - kept);
    }
}
